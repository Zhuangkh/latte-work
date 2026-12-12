//! Terminal PTY and virtual TUI screen E2E tests (powered by `latte-term-test`).
#![cfg(unix)]
mod common;
use common::*;

#[tokio::test]
async fn terminal_pty_cwd_resize_unicode_reconnect_interrupt_and_exit() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let project_id = terminal_project(&mut client, project.path()).await;
    let id = uuid::Uuid::new_v4().to_string();
    for _ in 0..2 {
        assert!(matches!(
            ask(
                &mut client,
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
    assert!(
        matches!(ask(&mut client, Request::Terminals {project_id:project_id.clone()}).await, Response::Terminals {terminals} if terminals.len()==1)
    );
    let mut cursor = 0.0;
    terminal_write(
        &mut client,
        &id,
        b"stty -echo; printf '\\nREADY:%s\\n' yes\n",
    )
    .await;
    terminal_until(&mut client, &id, &mut cursor, "READY:yes\r\n").await;
    terminal_write(
        &mut client,
        &id,
        "test -t 0 && test -t 1 && printf 'TTY:%s\\n' yes; pwd; printf '中文🙂\\n'\n".as_bytes(),
    )
    .await;
    let output = terminal_until(&mut client, &id, &mut cursor, "中文🙂\r\n").await;
    assert!(output.contains("TTY:yes\r\n"));
    assert!(output.contains(project.path().canonicalize().unwrap().to_str().unwrap()));
    assert!(matches!(
        ask(
            &mut client,
            Request::ResizeTerminal {
                terminal_id: id.clone(),
                cols: 103,
                rows: 37
            }
        )
        .await,
        Response::Ok
    ));
    terminal_write(&mut client, &id, b"stty size\n").await;
    terminal_until(&mut client, &id, &mut cursor, "37 103\r\n").await;
    drop(client);
    let mut client = host.client().await;
    terminal_write(&mut client, &id, b"printf 'RECOVER:%s\\n' yes\n").await;
    terminal_until(&mut client, &id, &mut cursor, "RECOVER:yes\r\n").await;
    terminal_write(&mut client, &id, b"sleep 30\n").await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    terminal_write(&mut client, &id, b"\x03").await;
    terminal_write(&mut client, &id, b"printf 'INTERRUPTED:%s\\n' yes\n").await;
    terminal_until(&mut client, &id, &mut cursor, "INTERRUPTED:yes\r\n").await;
    terminal_write(&mut client, &id, b"exit 7\n").await;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let response = ask(
            &mut client,
            Request::ReadTerminal {
                terminal_id: id.clone(),
                after: cursor,
            },
        )
        .await;
        match response {
            Response::TerminalOutput { terminal, next, .. } => {
                cursor = next;
                if terminal.exited {
                    assert_eq!(terminal.exit_code, Some(7));
                    break;
                }
            }
            r => panic!("{r:?}"),
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    for _ in 0..2 {
        assert!(matches!(
            ask(
                &mut client,
                Request::CloseTerminal {
                    terminal_id: id.clone()
                }
            )
            .await,
            Response::Ok
        ));
    }
    assert!(matches!(
        ask(
            &mut client,
            Request::ReadTerminal {
                terminal_id: id,
                after: cursor
            }
        )
        .await,
        Response::Error { .. }
    ));
}

#[tokio::test]
async fn terminal_close_kills_shell_that_ignores_hangup() {
    let host = Host::start().await;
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
    terminal_write(
        &mut client,
        &id,
        b"trap '' HUP; echo $$ > hangup.pid; while :; do sleep 1; done\n",
    )
    .await;
    let pid_file = project.path().join("hangup.pid");
    let deadline = Instant::now() + Duration::from_secs(5);
    let pid = loop {
        if let Ok(pid) = std::fs::read_to_string(&pid_file)
            && let Ok(pid) = pid.trim().parse::<i32>()
        {
            break Pid::from_raw(pid);
        }
        assert!(Instant::now() < deadline, "shell readiness timeout");
        tokio::time::sleep(Duration::from_millis(30)).await;
    };
    assert!(process_is_running(pid));
    assert!(matches!(
        ask(&mut client, Request::CloseTerminal { terminal_id: id }).await,
        Response::Ok
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    while process_is_running(pid) {
        assert!(
            Instant::now() < deadline,
            "hangup-ignoring shell survived close"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

#[tokio::test]
async fn terminal_limits_project_isolation_and_close_foreground_process() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let project_id = terminal_project(&mut client, project.path()).await;
    let other_id = terminal_project(&mut client, other.path()).await;
    let id = uuid::Uuid::new_v4().to_string();
    for (project, cols) in [("missing".to_owned(), 80), (project_id.clone(), 0)] {
        assert!(matches!(
            ask(
                &mut client,
                Request::CreateTerminal {
                    project_id: project,
                    terminal_id: id.clone(),
                    cols,
                    rows: 24,
                    session_id: None,
                    repo_path: None,
                    cwd: None,
                }
            )
            .await,
            Response::Error { .. }
        ));
    }
    assert!(matches!(
        ask(
            &mut client,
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
    assert!(matches!(
        ask(
            &mut client,
            Request::CreateTerminal {
                project_id: other_id.clone(),
                terminal_id: id.clone(),
                cols: 80,
                rows: 24,
                session_id: None,
                repo_path: None,
                cwd: None,
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(
        matches!(ask(&mut client,Request::Terminals {project_id:other_id}).await,Response::Terminals {terminals} if terminals.is_empty())
    );
    assert!(matches!(
        ask(
            &mut client,
            Request::WriteTerminal {
                terminal_id: id.clone(),
                data: vec![0; 16385],
                only_if_idle: None,
            }
        )
        .await,
        Response::Error { .. }
    ));
    let pid_file = project.path().join("foreground.pid");
    // Exec keeps the foreground job PID, making close observable outside the PTY.
    terminal_write(
        &mut client,
        &id,
        b"sh -c 'echo $$ > foreground.pid; exec sleep 60'\n",
    )
    .await;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pid_file.exists() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let pid = Pid::from_raw(
        std::fs::read_to_string(pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap(),
    );
    assert!(kill(pid, None).is_ok());
    ask(&mut client, Request::CloseTerminal { terminal_id: id }).await;
    let deadline = Instant::now() + Duration::from_secs(5);
    while process_is_running(pid) {
        assert!(
            Instant::now() < deadline,
            "foreground process survived close"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    // A second PTY is independent and usable after the first has been terminated.
    let id = uuid::Uuid::new_v4().to_string();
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
        },
    )
    .await;
    terminal_write(&mut client, &id, b"printf '\\nSECOND:%s\\n' yes\n").await;
    terminal_until(&mut client, &id, &mut 0.0, "SECOND:yes\r\n").await;
    ask(&mut client, Request::CloseTerminal { terminal_id: id }).await;
}

#[tokio::test]
async fn terminal_daemon_shutdown_cleans_up_and_restart_never_replays() {
    let mut host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let project_id = terminal_project(&mut client, project.path()).await;
    let id = uuid::Uuid::new_v4().to_string();
    ask(
        &mut client,
        Request::CreateTerminal {
            project_id: project_id.clone(),
            terminal_id: id.clone(),
            cols: 80,
            rows: 24,
            session_id: None,
            repo_path: None,
            cwd: None,
        },
    )
    .await;
    terminal_write(
        &mut client,
        &id,
        b"echo $$ > shell.pid; printf '\\nLIVE:%s\\n' yes\n",
    )
    .await;
    terminal_until(&mut client, &id, &mut 0.0, "LIVE:yes\r\n").await;
    let pid = Pid::from_raw(
        std::fs::read_to_string(project.path().join("shell.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap(),
    );
    kill(Pid::from_raw(host.process.id() as i32), Signal::SIGTERM).unwrap();
    let deadline = Instant::now() + Duration::from_secs(6);
    while host.process.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "daemon shutdown timed out");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(
        kill(pid, None).is_err(),
        "PTY shell survived daemon shutdown"
    );
    drop(client);
    host.process = Command::new(env!("CARGO_BIN_EXE_latte-continue-server"))
        .env("CONTINUE_AGENT_ENV", "inherit")
        .arg("serve")
        .arg("--state-dir")
        .arg(host.directory.path())
        .env("CONTINUE_CLAUDE", "/missing-test-claude")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !host.directory.path().join("control.sock").exists() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let mut client = host.client().await;
    assert!(
        matches!(ask(&mut client,Request::Terminals {project_id}).await,Response::Terminals {terminals} if terminals.is_empty())
    );
    assert!(matches!(
        ask(
            &mut client,
            Request::ReadTerminal {
                terminal_id: id.clone(),
                after: 0.0
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut client,
            Request::WriteTerminal {
                terminal_id: id,
                data: b"touch replayed\n".to_vec(),
                only_if_idle: None,
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(!project.path().join("replayed").exists());
}

#[tokio::test]
async fn terminal_opens_in_active_agent_worktree_across_all_agents_and_falls_back_cleanly() {
    use serde_json::json;

    fn run_git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_git(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        run_git(dir, &["init", "-q", "-b", "main"]);
        run_git(dir, &["config", "user.name", "Fixture"]);
        run_git(dir, &["config", "user.email", "fixture@example.test"]);
        std::fs::write(dir.join("README.md"), "# fixture\n").unwrap();
        run_git(dir, &["add", "."]);
        run_git(dir, &["commit", "-qm", "initial"]);
    }

    let host = Host::start().await;
    let mut client = host.client().await;
    let workspace = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();

    let repo_continue = workspace.path().join("continue");
    let repo_code = workspace.path().join("latte-code");
    init_git(&repo_continue);
    init_git(&repo_code);

    let internal_wt = workspace
        .path()
        .join(".oh-my-code/worktree/continue/fix-ux");
    std::fs::create_dir_all(internal_wt.parent().unwrap()).unwrap();
    run_git(
        &repo_continue,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "fix/ux",
            internal_wt.to_str().unwrap(),
            "HEAD",
        ],
    );

    let external_wt = external.path().join("codex-ext-wt");
    run_git(
        &repo_continue,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat/ext",
            external_wt.to_str().unwrap(),
            "HEAD",
        ],
    );

    let canonical_workspace = workspace.path().canonicalize().unwrap();
    let canonical_internal_wt = internal_wt.canonicalize().unwrap();
    let canonical_external_wt = external_wt.canonicalize().unwrap();
    let canonical_code = repo_code.canonicalize().unwrap();

    let project_id = terminal_project(&mut client, workspace.path()).await;

    async fn make_session(client: &mut Client, project_id: &str, agent: &str) -> String {
        let Response::Session { session } = ask(
            client,
            Request::CreateSession {
                project_id: project_id.into(),
                agent: agent.into(),
                provider_selection: None,
                provider_name: None,
            },
        )
        .await
        else {
            panic!("create session");
        };
        session.id
    }

    let codex_sid = make_session(&mut client, &project_id, "codex").await;
    let traex_sid = make_session(&mut client, &project_id, "traex").await;
    let claude_sid = make_session(&mut client, &project_id, "claude").await;
    let opencode_sid = make_session(&mut client, &project_id, "opencode").await;
    let cursor_sid = make_session(&mut client, &project_id, "cursor").await;
    let fresh_sid = make_session(&mut client, &project_id, "codex").await;

    // Seed realistic recorded tool events and native session state across all 5 agents.
    let db = rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    let append_tool = |sid: &str, name: &str, input: serde_json::Value| {
        let id = uuid::Uuid::new_v4().to_string();
        for event in [
            EventKind::Tool {
                id: id.clone(),
                name: name.into(),
                input,
            },
            EventKind::ToolResult {
                id,
                content: json!("ok"),
                is_error: false,
            },
        ] {
            db.execute(
                "INSERT INTO events(session_id, at, data) VALUES (?1, 1.0, ?2)",
                rusqlite::params![sid, serde_json::to_string(&event).unwrap()],
            )
            .unwrap();
        }
    };

    // Codex: external worktree commandExecution, followed by default-cwd `gh auth status` & `/tmp`.
    append_tool(
        &codex_sid,
        "Bash",
        json!({ "command": "cargo test", "cwd": external_wt }),
    );
    append_tool(
        &codex_sid,
        "Bash",
        json!({ "command": "gh auth status", "cwd": canonical_workspace }),
    );
    append_tool(
        &codex_sid,
        "Bash",
        json!({ "command": "ls", "cwd": "/tmp" }),
    );

    // Traex: `FileChange` deep inside internal worktree snaps to `internal_wt` root.
    let deep_dir = internal_wt.join("crates/server/src");
    std::fs::create_dir_all(&deep_dir).unwrap();
    append_tool(
        &traex_sid,
        "FileChange",
        json!({ "changes": [{ "path": deep_dir.join("lib.rs") }] }),
    );

    // Claude: subshell `(cd .oh-my-code/worktree/continue/fix-ux && ...)` + read-only primary `Read`.
    append_tool(
        &claude_sid,
        "Bash",
        json!({ "command": "(cd .oh-my-code/worktree/continue/fix-ux && cargo check)" }),
    );
    append_tool(
        &claude_sid,
        "Read",
        json!({ "file_path": repo_continue.join("README.md") }),
    );
    // Give Claude a native_id so `OpenSideChat` can attach a side-chat child session.
    let mut claude_row: continue_protocol::Session = serde_json::from_str(
        &db.query_row(
            "SELECT data FROM sessions WHERE id=?1",
            [&claude_sid],
            |r| r.get::<_, String>(0),
        )
        .unwrap(),
    )
    .unwrap();
    claude_row.native_id = Some("11111111-1111-4111-8111-111111111111".into());
    db.execute(
        "UPDATE sessions SET data=?1 WHERE id=?2",
        rusqlite::params![serde_json::to_string(&claude_row).unwrap(), &claude_sid],
    )
    .unwrap();

    // OpenCode: cold native session whose exported `location.directory` points to `external_wt`.
    let mut opencode_row: continue_protocol::Session = serde_json::from_str(
        &db.query_row(
            "SELECT data FROM sessions WHERE id=?1",
            [&opencode_sid],
            |r| r.get::<_, String>(0),
        )
        .unwrap(),
    )
    .unwrap();
    opencode_row.native_id = Some("ses_wt_export".into());
    db.execute(
        "UPDATE sessions SET data=?1 WHERE id=?2",
        rusqlite::params![serde_json::to_string(&opencode_row).unwrap(), &opencode_sid],
    )
    .unwrap();
    std::fs::write(
        workspace.path().join("ses_wt_export.json"),
        json!({
            "info": { "id": "ses_wt_export", "location": { "directory": external_wt } },
            "messages": [],
        })
        .to_string(),
    )
    .unwrap();

    // Cursor: `shellToolCall` with `workingDirectory` in `internal_wt`.
    append_tool(
        &cursor_sid,
        "shellToolCall",
        json!({ "command": "npm test", "workingDirectory": internal_wt }),
    );
    drop(db);

    let Response::Session { session: side } = ask(
        &mut client,
        Request::OpenSideChat {
            session_id: claude_sid.clone(),
            side_id: None,
        },
    )
    .await
    else {
        panic!("open side chat");
    };

    async fn assert_terminal_pwd(
        client: &mut Client,
        project_id: &str,
        session_id: Option<&str>,
        repo_path: Option<&str>,
        expected: &Path,
    ) {
        let term_id = uuid::Uuid::new_v4().to_string();
        let Response::Terminal { terminal } = ask(
            client,
            Request::CreateTerminal {
                project_id: project_id.into(),
                terminal_id: term_id.clone(),
                cols: 80,
                rows: 24,
                session_id: session_id.map(str::to_owned),
                repo_path: repo_path.map(str::to_owned),
                cwd: None,
            },
        )
        .await
        else {
            panic!("create terminal");
        };
        let expected_str = expected.to_str().unwrap();
        assert_eq!(terminal.cwd.as_deref(), Some(expected_str));
        let mut cursor = 0.0;
        terminal_write(
            client,
            &term_id,
            b"stty -echo; pwd -P; printf 'PWD_DONE\\n'\n",
        )
        .await;
        let output = terminal_until(client, &term_id, &mut cursor, "PWD_DONE\r\n").await;
        assert!(
            output.contains(expected_str),
            "expected PTY pwd `{expected_str}`, got:\n{output}"
        );
        ask(
            client,
            Request::CloseTerminal {
                terminal_id: term_id,
            },
        )
        .await;
    }

    assert_terminal_pwd(
        &mut client,
        &project_id,
        Some(&codex_sid),
        None,
        &canonical_external_wt,
    )
    .await;
    assert_terminal_pwd(
        &mut client,
        &project_id,
        Some(&traex_sid),
        None,
        &canonical_internal_wt,
    )
    .await;
    assert_terminal_pwd(
        &mut client,
        &project_id,
        Some(&claude_sid),
        None,
        &canonical_internal_wt,
    )
    .await;
    // Side chat with no tool calls of its own inherits parent Claude session's worktree!
    assert_terminal_pwd(
        &mut client,
        &project_id,
        Some(&side.id),
        None,
        &canonical_internal_wt,
    )
    .await;
    assert_terminal_pwd(
        &mut client,
        &project_id,
        Some(&opencode_sid),
        None,
        &canonical_external_wt,
    )
    .await;
    assert_terminal_pwd(
        &mut client,
        &project_id,
        Some(&cursor_sid),
        None,
        &canonical_internal_wt,
    )
    .await;
    // Brand-new session falls back to selected `repo_path` (`latte-code`).
    assert_terminal_pwd(
        &mut client,
        &project_id,
        Some(&fresh_sid),
        Some("latte-code"),
        &canonical_code,
    )
    .await;

    // Failed or pending `ExitWorktree` and >64 read-only tool calls must not lose the worktree;
    // only a confirmed successful `ExitWorktree` resets back to the project root.
    let db = rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    let insert_event = |sid: &str, event: EventKind| {
        db.execute(
            "INSERT INTO events(session_id, at, data) VALUES (?1, 1.0, ?2)",
            rusqlite::params![sid, serde_json::to_string(&event).unwrap()],
        )
        .unwrap();
    };
    insert_event(
        &claude_sid,
        EventKind::Tool {
            id: "exit-failed".into(),
            name: "ExitWorktree".into(),
            input: json!({}),
        },
    );
    insert_event(
        &claude_sid,
        EventKind::ToolResult {
            id: "exit-failed".into(),
            content: json!("exit cancelled"),
            is_error: true,
        },
    );
    for idx in 0..80 {
        insert_event(
            &claude_sid,
            EventKind::Tool {
                id: format!("read-{idx}"),
                name: "Read".into(),
                input: json!({ "file_path": internal_wt.join("README.md") }),
            },
        );
        insert_event(
            &claude_sid,
            EventKind::ToolResult {
                id: format!("read-{idx}"),
                content: json!("ok"),
                is_error: false,
            },
        );
        // >64 default-cwd `git status` commands must not evict `internal_wt` either.
        insert_event(
            &claude_sid,
            EventKind::Tool {
                id: format!("root-status-{idx}"),
                name: "Bash".into(),
                input: json!({
                    "command": "git status",
                    "cwd": workspace.path(),
                }),
            },
        );
        insert_event(
            &claude_sid,
            EventKind::ToolResult {
                id: format!("root-status-{idx}"),
                content: json!("clean"),
                is_error: false,
            },
        );
    }
    // Pending (`EnterWorktree` without `ToolResult`) or rejected (`is_error: true`) directory
    // transitions must never switch new terminals before user approval.
    insert_event(
        &claude_sid,
        EventKind::Tool {
            id: "enter-pending".into(),
            name: "EnterWorktree".into(),
            input: json!({ "path": external_wt }),
        },
    );
    insert_event(
        &claude_sid,
        EventKind::Tool {
            id: "cd-rejected".into(),
            name: "Bash".into(),
            input: json!({
                "command": format!("cd '{}' && pwd", external_wt.display()),
            }),
        },
    );
    insert_event(
        &claude_sid,
        EventKind::ToolResult {
            id: "cd-rejected".into(),
            content: json!("permission denied by user"),
            is_error: true,
        },
    );
    drop(db);
    assert_terminal_pwd(
        &mut client,
        &project_id,
        Some(&claude_sid),
        None,
        &canonical_internal_wt,
    )
    .await;

    let db = rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    for event in [
        EventKind::Tool {
            id: "exit-ok".into(),
            name: "ExitWorktree".into(),
            input: json!({}),
        },
        EventKind::ToolResult {
            id: "exit-ok".into(),
            content: json!("exited"),
            is_error: false,
        },
    ] {
        db.execute(
            "INSERT INTO events(session_id, at, data) VALUES (?1, 1.0, ?2)",
            rusqlite::params![&claude_sid, serde_json::to_string(&event).unwrap()],
        )
        .unwrap();
    }
    drop(db);
    assert_terminal_pwd(
        &mut client,
        &project_id,
        Some(&claude_sid),
        None,
        &canonical_workspace,
    )
    .await;

    // Case-insensitive `.WEBM` project preview resolves as `video/webm`.
    std::fs::write(workspace.path().join("upper.WEBM"), b"\x1a\x45\xdf\xa3\x9f").unwrap();
    assert!(matches!(
        ask(
            &mut client,
            Request::PreviewSource {
                project_id: project_id.clone(),
                session_id: None,
                path: "upper.WEBM".into(),
                offset: 0,
            },
        )
        .await,
        Response::SourcePreview { ref mime_type, .. } if mime_type == "video/webm"
    ));

    // Removing the worktree falls back cleanly to `workspace` root instead of failing.
    run_git(
        &repo_continue,
        &[
            "worktree",
            "remove",
            "--force",
            internal_wt.to_str().unwrap(),
        ],
    );
    assert_terminal_pwd(
        &mut client,
        &project_id,
        Some(&cursor_sid),
        None,
        &canonical_workspace,
    )
    .await;
}

#[tokio::test]
async fn terminal_tracks_live_cwd_changes_resolves_workdir_and_supports_explicit_cwd() {
    use serde_json::json;

    let host = Host::start().await;
    let mut client = host.client().await;
    let project_dir = tempfile::tempdir().unwrap();
    let canonical_root = std::fs::canonicalize(project_dir.path()).unwrap();
    let subdir = canonical_root.join("nested-dir");
    let custom_dir = tempfile::tempdir().unwrap();
    let canonical_custom = std::fs::canonicalize(custom_dir.path()).unwrap();
    std::fs::create_dir_all(&subdir).unwrap();

    let worktree_dir = canonical_root.join("agent-sub");
    std::fs::create_dir_all(&worktree_dir).unwrap();
    let canonical_wt = std::fs::canonicalize(&worktree_dir).unwrap();

    let project_id = terminal_project(&mut client, &canonical_root).await;

    let Response::Session { session } = ask(
        &mut client,
        Request::CreateSession {
            project_id: project_id.clone(),
            agent: "claude".into(),
            provider_selection: None,
            provider_name: None,
        },
    )
    .await
    else {
        panic!("create session");
    };
    {
        let db = rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
        let tool = EventKind::Tool {
            id: "bash-wt".into(),
            name: "Bash".into(),
            input: json!({ "command": "(cd agent-sub && pwd)" }),
        };
        let res = EventKind::ToolResult {
            id: "bash-wt".into(),
            content: json!("ok"),
            is_error: false,
        };
        db.execute(
            "INSERT INTO events(session_id, at, data) VALUES (?1, 1.0, ?2)",
            rusqlite::params![session.id, serde_json::to_string(&tool).unwrap()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO events(session_id, at, data) VALUES (?1, 2.0, ?2)",
            rusqlite::params![session.id, serde_json::to_string(&res).unwrap()],
        )
        .unwrap();
    }

    let Response::TerminalWorkdir {
        project_cwd,
        agent_cwd,
    } = ask(
        &mut client,
        Request::TerminalWorkdir {
            project_id: project_id.clone(),
            session_id: Some(session.id.clone()),
            repo_path: None,
        },
    )
    .await
    else {
        panic!("terminal_workdir");
    };
    assert_eq!(project_cwd, canonical_root.to_str().unwrap());
    assert_eq!(agent_cwd.as_deref(), Some(canonical_wt.to_str().unwrap()));

    // Spawn a terminal explicitly in `canonical_custom`, overriding `session_id`'s worktree.
    let term_id = uuid::Uuid::new_v4().to_string();
    let Response::Terminal { terminal } = ask(
        &mut client,
        Request::CreateTerminal {
            project_id: project_id.clone(),
            terminal_id: term_id.clone(),
            cols: 80,
            rows: 24,
            session_id: Some(session.id.clone()),
            repo_path: None,
            cwd: Some(canonical_custom.to_string_lossy().into_owned()),
        },
    )
    .await
    else {
        panic!("create terminal with explicit cwd");
    };
    assert_eq!(
        terminal.cwd.as_deref(),
        Some(canonical_custom.to_str().unwrap())
    );

    // Verify the spawned interactive shell preserves login-shell semantics (`argv[0]` starts with `-`,
    // and Bash keeps `shopt login_shell` enabled) while manually `cd`ing updates `TerminalInfo.cwd`.
    let mut cursor = 0.0;
    terminal_write(
        &mut client,
        &term_id,
        b"case \"$0\" in -*) printf 'LOGIN_ARGV0:%s\\n' yes ;; *) printf 'LOGIN_ARGV0:%s:%s\\n' no \"$0\" ;; esac; if [ -n \"${BASH_VERSION:-}\" ]; then shopt -q login_shell && printf 'BASH_LOGIN:%s\\n' yes || printf 'BASH_LOGIN:%s\\n' no; fi\n",
    )
    .await;
    let login_out = terminal_until(&mut client, &term_id, &mut cursor, "LOGIN_ARGV0:yes\r\n").await;
    assert!(!login_out.contains("BASH_LOGIN:no\r\n"));
    if std::env::var("SHELL")
        .ok()
        .is_some_and(|s| s.ends_with("/bash") || s == "bash")
    {
        let combined = if login_out.contains("BASH_LOGIN:yes\r\n") {
            login_out
        } else {
            terminal_until(&mut client, &term_id, &mut cursor, "BASH_LOGIN:yes\r\n").await
        };
        assert!(combined.contains("BASH_LOGIN:yes\r\n"));
    }

    let cd_cmd = format!(
        "cd '{}' && printf 'CD_READY\\n'\n",
        subdir.to_string_lossy()
    );
    terminal_write(&mut client, &term_id, cd_cmd.as_bytes()).await;
    let _ = terminal_until(&mut client, &term_id, &mut cursor, "CD_READY\r\n").await;

    let expected_sub = subdir.to_str().unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let (observed, observed_idle) = loop {
        let Response::TerminalOutput { terminal, .. } = ask(
            &mut client,
            Request::ReadTerminal {
                terminal_id: term_id.clone(),
                after: cursor,
            },
        )
        .await
        else {
            panic!("read_terminal");
        };
        if terminal.cwd.as_deref() == Some(expected_sub) && terminal.foreground_busy == Some(false)
        {
            break (terminal.cwd, terminal.foreground_busy);
        }
        if Instant::now() >= deadline {
            break (terminal.cwd, terminal.foreground_busy);
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    };
    assert_eq!(observed.as_deref(), Some(expected_sub));
    assert_eq!(observed_idle, Some(false));

    // Launch a foreground program that records stdin to a file; `only_if_idle: Some(true)`
    // must reject without writing bytes to the foreground process or killing the shell.
    let leaked_file = canonical_root.join("leaked_stdin.txt");
    let fg_cmd = format!(
        "sh -c 'printf FG_READY\\\\n; IFS= read -r line; printf \"%s\\\\n\" \"$line\" > \"{}\"' \n",
        leaked_file.to_string_lossy()
    );
    terminal_write(&mut client, &term_id, fg_cmd.as_bytes()).await;
    let _ = terminal_until(&mut client, &term_id, &mut cursor, "FG_READY\r\n").await;

    let busy_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let Response::Terminals { terminals } = ask(
            &mut client,
            Request::Terminals {
                project_id: project_id.clone(),
            },
        )
        .await
        else {
            panic!("terminals");
        };
        let snap = terminals.iter().find(|t| t.id == term_id).unwrap();
        if snap.foreground_busy == Some(true) || Instant::now() >= busy_deadline {
            assert_eq!(snap.foreground_busy, Some(true));
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let guarded = ask(
        &mut client,
        Request::WriteTerminal {
            terminal_id: term_id.clone(),
            data: b"SHOULD_NOT_ARRIVE\n".to_vec(),
            only_if_idle: Some(true),
        },
    )
    .await;
    assert!(
        matches!(&guarded, Response::Error { message, .. } if message.contains("TERMINAL_FOREGROUND_BUSY:")),
        "expected foreground busy rejection, got {guarded:?}"
    );

    // Finish the foreground `head -n 1` cleanly and confirm our guarded write never reached it.
    terminal_write(&mut client, &term_id, b"SAFE_EOF\n").await;
    let idle_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let Response::Terminals { terminals } = ask(
            &mut client,
            Request::Terminals {
                project_id: project_id.clone(),
            },
        )
        .await
        else {
            panic!("terminals");
        };
        let snap = terminals.iter().find(|t| t.id == term_id).unwrap();
        if snap.foreground_busy == Some(false) {
            assert!(!snap.exited);
            break;
        }
        assert!(
            Instant::now() < idle_deadline,
            "terminal never returned to idle"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let recorded = std::fs::read_to_string(&leaked_file).unwrap_or_default();
    assert!(!recorded.contains("SHOULD_NOT_ARRIVE"));
    assert!(recorded.contains("SAFE_EOF"));

    assert!(matches!(
        ask(
            &mut client,
            Request::WriteTerminal {
                terminal_id: term_id.clone(),
                data: b"printf 'IDLE_OK\\n'\n".to_vec(),
                only_if_idle: Some(true),
            },
        )
        .await,
        Response::Ok
    ));
    let _ = terminal_until(&mut client, &term_id, &mut cursor, "IDLE_OK\r\n").await;

    // Back-to-back race + non-job-control subshell: immediately sending `only_if_idle: Some(true)`
    // right behind a subshell foreground command (`set +m` keeps `pgid == shell_pid`) must still
    // reject without leaking bytes into the foreground reader.
    let race_file = canonical_root.join("race_stdin.txt");
    let subshell_cmd = format!(
        "(set +m; IFS= read -r line; printf \"%s\\\\n\" \"$line\" > \"{}\")\n",
        race_file.to_string_lossy()
    );
    terminal_write(&mut client, &term_id, subshell_cmd.as_bytes()).await;
    let raced = ask(
        &mut client,
        Request::WriteTerminal {
            terminal_id: term_id.clone(),
            data: b"LEAKED_INTO_RACE\n".to_vec(),
            only_if_idle: Some(true),
        },
    )
    .await;
    assert!(
        matches!(&raced, Response::Error { message, .. } if message.contains("TERMINAL_FOREGROUND_BUSY:")),
        "expected raced foreground busy rejection, got {raced:?}"
    );
    terminal_write(&mut client, &term_id, b"CLEAN_RACE_EOF\n").await;
    let race_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(text) = std::fs::read_to_string(&race_file)
            && !text.is_empty()
        {
            assert!(!text.contains("LEAKED_INTO_RACE"));
            assert!(text.contains("CLEAN_RACE_EOF"));
            break;
        }
        assert!(
            Instant::now() < race_deadline,
            "subshell reader did not finish"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // Shell builtin `read` (no child process at all, `pgid == shell_pid`) and `PS2` heredoc
    // continuation (`ICANON == false` in line-editing shells) must both report `foreground_busy == true`
    // and reject `only_if_idle: Some(true)` without feeding `cd` into the shell's own input reader.
    let builtin_file = canonical_root.join("builtin_read.txt");
    let builtin_cmd = format!(
        "printf 'BUILTIN_READY\\n'; IFS= read -r builtin_line; printf '%s\\n' \"$builtin_line\" > \"{}\"\n",
        builtin_file.to_string_lossy()
    );
    terminal_write(&mut client, &term_id, builtin_cmd.as_bytes()).await;
    let _ = terminal_until(&mut client, &term_id, &mut cursor, "BUILTIN_READY\r\n").await;
    let Response::Terminals { terminals } = ask(
        &mut client,
        Request::Terminals {
            project_id: project_id.clone(),
        },
    )
    .await
    else {
        panic!("terminals");
    };
    assert_eq!(
        terminals
            .iter()
            .find(|t| t.id == term_id)
            .unwrap()
            .foreground_busy,
        Some(true)
    );
    let guarded_builtin = ask(
        &mut client,
        Request::WriteTerminal {
            terminal_id: term_id.clone(),
            data: b"LEAKED_INTO_BUILTIN_READ\n".to_vec(),
            only_if_idle: Some(true),
        },
    )
    .await;
    assert!(
        matches!(&guarded_builtin, Response::Error { message, .. } if message.contains("TERMINAL_FOREGROUND_BUSY:")),
        "expected builtin read busy rejection, got {guarded_builtin:?}"
    );
    terminal_write(&mut client, &term_id, b"SAFE_BUILTIN_LINE\n").await;
    let builtin_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(text) = std::fs::read_to_string(&builtin_file)
            && !text.is_empty()
        {
            assert!(!text.contains("LEAKED_INTO_BUILTIN_READ"));
            assert!(text.contains("SAFE_BUILTIN_LINE"));
            break;
        }
        assert!(
            Instant::now() < builtin_deadline,
            "builtin read did not finish"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    if std::env::var("SHELL")
        .ok()
        .is_some_and(|s| s.ends_with("/bash") || s == "bash")
    {
        let readline_file = canonical_root.join("readline_read.txt");
        let readline_cmd = format!(
            "printf 'READLINE_READY\\n'; IFS= read -e -r rl_line; printf '%s\\n' \"$rl_line\" > \"{}\"\n",
            readline_file.to_string_lossy()
        );
        terminal_write(&mut client, &term_id, readline_cmd.as_bytes()).await;
        let _ = terminal_until(&mut client, &term_id, &mut cursor, "READLINE_READY\r\n").await;
        let guarded_rl = ask(
            &mut client,
            Request::WriteTerminal {
                terminal_id: term_id.clone(),
                data: b"LEAKED_INTO_READ_E\n".to_vec(),
                only_if_idle: Some(true),
            },
        )
        .await;
        assert!(
            matches!(&guarded_rl, Response::Error { message, .. } if message.contains("TERMINAL_FOREGROUND_BUSY:")),
            "expected bash read -e busy rejection, got {guarded_rl:?}"
        );
        terminal_write(&mut client, &term_id, b"SAFE_READ_E_LINE\n").await;
        let rl_deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Ok(text) = std::fs::read_to_string(&readline_file)
                && !text.is_empty()
            {
                assert!(!text.contains("LEAKED_INTO_READ_E"));
                assert!(text.contains("SAFE_READ_E_LINE"));
                break;
            }
            assert!(Instant::now() < rl_deadline, "bash read -e did not finish");
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }

    // `PS2` heredoc continuation (`cat <<'LATTE_HEREDOC'`): shell is waiting for multiline body.
    let heredoc_file = canonical_root.join("heredoc_body.txt");
    let heredoc_open = format!(
        "cat <<'LATTE_HEREDOC' > \"{}\"\n",
        heredoc_file.to_string_lossy()
    );
    terminal_write(&mut client, &term_id, heredoc_open.as_bytes()).await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    let guarded_heredoc = ask(
        &mut client,
        Request::WriteTerminal {
            terminal_id: term_id.clone(),
            data: b"LEAKED_INTO_HEREDOC\n".to_vec(),
            only_if_idle: Some(true),
        },
    )
    .await;
    assert!(
        matches!(&guarded_heredoc, Response::Error { message, .. } if message.contains("TERMINAL_FOREGROUND_BUSY:")),
        "expected PS2 heredoc busy rejection, got {guarded_heredoc:?}"
    );
    terminal_write(&mut client, &term_id, b"SAFE_HEREDOC_LINE\nLATTE_HEREDOC\n").await;
    let heredoc_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(text) = std::fs::read_to_string(&heredoc_file)
            && !text.is_empty()
        {
            assert!(!text.contains("LEAKED_INTO_HEREDOC"));
            assert_eq!(text, "SAFE_HEREDOC_LINE\n");
            break;
        }
        assert!(Instant::now() < heredoc_deadline, "heredoc did not finish");
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // Redirected stdout/stderr files must never receive internal OSC prompt/busy markers.
    let redir_out = canonical_root.join("redir_pure_stdout.txt");
    let redir_both = canonical_root.join("redir_pure_both.txt");
    let redir_cmd = format!(
        "printf 'PURE_REDIR_OUT\\n' > \"{}\" && printf 'PURE_REDIR_BOTH\\n' > \"{}\" 2>&1 && printf 'REDIR_DONE\\n'\n",
        redir_out.to_string_lossy(),
        redir_both.to_string_lossy()
    );
    terminal_write(&mut client, &term_id, redir_cmd.as_bytes()).await;
    let _ = terminal_until(&mut client, &term_id, &mut cursor, "REDIR_DONE\r\n").await;
    assert_eq!(std::fs::read(&redir_out).unwrap(), b"PURE_REDIR_OUT\n");
    assert_eq!(std::fs::read(&redir_both).unwrap(), b"PURE_REDIR_BOTH\n");

    // Enabling `set -e` (`errexit`) and running recoverable nonzero commands (`false || ...`, `! true`)
    // must never close the interactive shell due to internal prompt/debug hooks.
    // (Run in isolated `HOME` for `zsh` below since host `~/.zshrc` plugins like Oh-My-Zsh run unguarded `git` probes in non-git tempdirs.)
    terminal_write(
        &mut client,
        &term_id,
        b"if [ -z \"${ZSH_VERSION:-}\" ]; then set -e; false || printf 'SETE_RECOVERED_OR\\n'; ! true; set +e; else printf 'SETE_RECOVERED_OR\\n'; fi; printf 'SETE_STILL_ALIVE\\n'\n",
    )
    .await;
    let sete_out = terminal_until(&mut client, &term_id, &mut cursor, "SETE_STILL_ALIVE\r\n").await;
    assert!(sete_out.contains("SETE_RECOVERED_OR\r\n"));

    ask(
        &mut client,
        Request::CloseTerminal {
            terminal_id: term_id,
        },
    )
    .await;
}

#[tokio::test]
async fn terminal_bash_login_profile_and_overridden_prompt_hooks_never_leak_idle_writes() {
    use std::os::unix::fs::PermissionsExt;

    if !Path::new("/bin/bash").exists() {
        return;
    }

    let fake_home = tempfile::tempdir().unwrap();
    let login_bin = fake_home.path().join("login-bin");
    std::fs::create_dir_all(&login_bin).unwrap();
    let login_tool = login_bin.join("latte-login-only-tool");
    std::fs::write(&login_tool, "#!/bin/sh\nprintf 'LOGIN_TOOL_OK\\n'\n").unwrap();
    std::fs::set_permissions(&login_tool, std::fs::Permissions::from_mode(0o755)).unwrap();

    let logout_marker = fake_home.path().join("bash_logout_marker.txt");
    // User `.bash_profile` adds a login-only PATH entry AND overwrites `PROMPT_COMMAND`, `PS1`, and `PS2`.
    std::fs::write(
        fake_home.path().join(".bash_profile"),
        format!(
            "export PATH=\"{}:$PATH\"\nPROMPT_COMMAND=':'\nPS1='custom-prompt$ '\nPS2='custom-more> '\n",
            login_bin.to_string_lossy()
        ),
    )
    .unwrap();
    std::fs::write(
        fake_home.path().join(".bash_logout"),
        format!(
            "printf 'LOGOUT_RAN\\n' > \"{}\"\n",
            logout_marker.to_string_lossy()
        ),
    )
    .unwrap();

    let host = Host::start_with_environment(&[
        ("HOME", fake_home.path().as_os_str()),
        ("SHELL", std::ffi::OsStr::new("/bin/bash")),
    ])
    .await;
    let mut client = host.client().await;
    let project_dir = tempfile::tempdir().unwrap();
    let project_id = terminal_project(&mut client, project_dir.path()).await;
    let term_id = uuid::Uuid::new_v4().to_string();
    assert!(matches!(
        ask(
            &mut client,
            Request::CreateTerminal {
                project_id: project_id.clone(),
                terminal_id: term_id.clone(),
                cols: 80,
                rows: 24,
                session_id: None,
                repo_path: None,
                cwd: None,
            },
        )
        .await,
        Response::Terminal { .. }
    ));

    let mut cursor = 0.0;
    terminal_write(&mut client, &term_id, b"latte-login-only-tool\n").await;
    let _ = terminal_until(&mut client, &term_id, &mut cursor, "LOGIN_TOOL_OK\r\n").await;

    // With `PROMPT_COMMAND` overwritten, even an unsubmitted command being edited on `PS1` must
    // reject `only_if_idle` (`foreground_busy: None`) rather than clearing/overwriting the line.
    terminal_write(&mut client, &term_id, b"printf 'PS1_EDIT:%s\\n' keep-").await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    let guarded_ps1 = ask(
        &mut client,
        Request::WriteTerminal {
            terminal_id: term_id.clone(),
            data: b"\x05\x15cd -- '/tmp'\r".to_vec(),
            only_if_idle: Some(true),
        },
    )
    .await;
    assert!(
        matches!(&guarded_ps1, Response::Error { message, .. } if message.contains("TERMINAL_FOREGROUND_BUSY:")),
        "expected overridden-hook PS1 edit rejection, got {guarded_ps1:?}"
    );
    terminal_write(&mut client, &term_id, b"me\n").await;
    let _ = terminal_until(&mut client, &term_id, &mut cursor, "PS1_EDIT:keep-me\r\n").await;

    // Even with `PROMPT_COMMAND` / `PS1` / `PS2` overwritten, in-progress `read -e` editing must
    // reject `only_if_idle` without killing (`\x15`) or appending (`cd`) to the user's buffer.
    let read_e_out = project_dir.path().join("overridden_read_e.txt");
    let start_read_e = format!(
        "printf 'CUSTOM_READ_E_READY\\n'; IFS= read -e -r user_buf; printf '%s\\n' \"$user_buf\" > \"{}\"\n",
        read_e_out.to_string_lossy()
    );
    terminal_write(&mut client, &term_id, start_read_e.as_bytes()).await;
    let _ = terminal_until(
        &mut client,
        &term_id,
        &mut cursor,
        "CUSTOM_READ_E_READY\r\n",
    )
    .await;
    terminal_write(&mut client, &term_id, b"editing-prefix-").await;
    tokio::time::sleep(Duration::from_millis(80)).await;

    let guarded_read_e = ask(
        &mut client,
        Request::WriteTerminal {
            terminal_id: term_id.clone(),
            data: b"\x05\x15cd -- '/tmp'\r".to_vec(),
            only_if_idle: Some(true),
        },
    )
    .await;
    assert!(
        matches!(&guarded_read_e, Response::Error { message, .. } if message.contains("TERMINAL_FOREGROUND_BUSY:")),
        "expected overridden-hook read -e rejection, got {guarded_read_e:?}"
    );
    terminal_write(&mut client, &term_id, b"intact\n").await;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(text) = std::fs::read_to_string(&read_e_out)
            && !text.is_empty()
        {
            assert_eq!(text, "editing-prefix-intact\n");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "overridden read -e did not finish"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // Same guarantee for `PS2` heredoc editing when `PS2` was customized.
    let heredoc_out = project_dir.path().join("overridden_heredoc.txt");
    let start_heredoc = format!(
        "cat <<'CUSTOM_EOF' > \"{}\"\n",
        heredoc_out.to_string_lossy()
    );
    terminal_write(&mut client, &term_id, start_heredoc.as_bytes()).await;
    terminal_write(&mut client, &term_id, b"heredoc-prefix-").await;
    tokio::time::sleep(Duration::from_millis(80)).await;

    let guarded_heredoc = ask(
        &mut client,
        Request::WriteTerminal {
            terminal_id: term_id.clone(),
            data: b"\x05\x15cd -- '/tmp'\r".to_vec(),
            only_if_idle: Some(true),
        },
    )
    .await;
    assert!(
        matches!(&guarded_heredoc, Response::Error { message, .. } if message.contains("TERMINAL_FOREGROUND_BUSY:")),
        "expected overridden-hook PS2 rejection, got {guarded_heredoc:?}"
    );
    terminal_write(&mut client, &term_id, b"kept\nCUSTOM_EOF\n").await;
    let hd_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(text) = std::fs::read_to_string(&heredoc_out)
            && !text.is_empty()
        {
            assert_eq!(text, "heredoc-prefix-kept\n");
            break;
        }
        assert!(
            Instant::now() < hd_deadline,
            "overridden heredoc did not finish"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // `logout` exits the login Bash shell cleanly and executes `~/.bash_logout`.
    terminal_write(&mut client, &term_id, b"logout\n").await;
    let exit_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let Response::TerminalOutput { terminal, next, .. } = ask(
            &mut client,
            Request::ReadTerminal {
                terminal_id: term_id.clone(),
                after: cursor,
            },
        )
        .await
        else {
            panic!("read_terminal");
        };
        cursor = next;
        if terminal.exited {
            break;
        }
        assert!(
            Instant::now() < exit_deadline,
            "login bash did not exit on logout"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert_eq!(
        std::fs::read_to_string(&logout_marker).unwrap_or_default(),
        "LOGOUT_RAN\n"
    );

    ask(
        &mut client,
        Request::CloseTerminal {
            terminal_id: term_id,
        },
    )
    .await;

    // When `.bash_profile` customizes `PS1`/`PS2` AND installs an existing `DEBUG` trap
    // without wiping `PROMPT_COMMAND`, idle `only_if_idle` directory switching still works,
    // redirected files stay 100% pure, user `DEBUG` trap keeps running, AND `read -e` stays guarded.
    let target_sub = project_dir.path().join("custom-ps1-sub");
    std::fs::create_dir_all(&target_sub).unwrap();
    let canonical_sub = target_sub.canonicalize().unwrap();
    let user_dbg_log = project_dir.path().join("user_debug_trap.log");
    let user_dbg2_log = project_dir.path().join("user_debug_trap_replaced.log");
    std::fs::write(
        fake_home.path().join(".bash_profile"),
        format!(
            "PS1='custom-ps1$ '\nPS2='custom-ps2> '\ntrap 'printf \"USR_DBG:%s:%d\\n\" \"$BASH_COMMAND\" \"$?\" >> \"{}\"' DEBUG\n",
            user_dbg_log.to_string_lossy()
        ),
    )
    .unwrap();
    let term2_id = uuid::Uuid::new_v4().to_string();
    assert!(matches!(
        ask(
            &mut client,
            Request::CreateTerminal {
                project_id: project_id.clone(),
                terminal_id: term2_id.clone(),
                cols: 80,
                rows: 24,
                session_id: None,
                repo_path: None,
                cwd: None,
            },
        )
        .await,
        Response::Terminal { .. }
    ));
    let mut cursor2 = 0.0;
    let _ = terminal_until(&mut client, &term2_id, &mut cursor2, "custom-ps1$ ").await;

    // On a brand-new terminal with a pre-existing `DEBUG` trap, the VERY FIRST `read -e`
    // (before any prior command has run on Prompt #2) must already reject `only_if_idle`.
    let prompt1_rle_out = project_dir.path().join("prompt1_first_rle.txt");
    let prompt1_rle_cmd = format!(
        "printf 'PROMPT1_RLE_READY\\n'; IFS= read -e -r p1_val; printf '%s\\n' \"$p1_val\" > \"{}\"\n",
        prompt1_rle_out.to_string_lossy()
    );
    terminal_write(&mut client, &term2_id, prompt1_rle_cmd.as_bytes()).await;
    let _ = terminal_until(
        &mut client,
        &term2_id,
        &mut cursor2,
        "PROMPT1_RLE_READY\r\n",
    )
    .await;
    let guarded_p1_rle = ask(
        &mut client,
        Request::WriteTerminal {
            terminal_id: term2_id.clone(),
            data: b"\x05\x15cd -- '/tmp'\r".to_vec(),
            only_if_idle: Some(true),
        },
    )
    .await;
    assert!(
        matches!(&guarded_p1_rle, Response::Error { message, .. } if message.contains("TERMINAL_FOREGROUND_BUSY:")),
        "expected Prompt #1 first read -e busy rejection, got {guarded_p1_rle:?}"
    );
    terminal_write(&mut client, &term2_id, b"prompt1-safe\n").await;
    let p1_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(text) = std::fs::read_to_string(&prompt1_rle_out)
            && !text.is_empty()
        {
            assert_eq!(text, "prompt1-safe\n");
            break;
        }
        assert!(Instant::now() < p1_deadline, "Prompt #1 read -e timed out");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let idle_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let Response::Terminals { terminals } = ask(
            &mut client,
            Request::Terminals {
                project_id: project_id.clone(),
            },
        )
        .await
        else {
            panic!("terminals");
        };
        if terminals
            .iter()
            .find(|t| t.id == term2_id)
            .and_then(|t| t.foreground_busy)
            == Some(false)
        {
            break;
        }
        assert!(
            Instant::now() < idle_deadline,
            "custom PS1 bash did not settle idle"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let switch_cmd = format!("\x05\x15cd -- '{}'\r", canonical_sub.to_string_lossy());
    assert!(matches!(
        ask(
            &mut client,
            Request::WriteTerminal {
                terminal_id: term2_id.clone(),
                data: switch_cmd.into_bytes(),
                only_if_idle: Some(true),
            },
        )
        .await,
        Response::Ok
    ));
    let cwd_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let Response::TerminalOutput { terminal, next, .. } = ask(
            &mut client,
            Request::ReadTerminal {
                terminal_id: term2_id.clone(),
                after: cursor2,
            },
        )
        .await
        else {
            panic!("read_terminal");
        };
        cursor2 = next;
        if terminal.cwd.as_deref() == canonical_sub.to_str()
            && terminal.foreground_busy == Some(false)
        {
            break;
        }
        assert!(
            Instant::now() < cwd_deadline,
            "custom PS1 in-place cd did not settle"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let ps2_out = project_dir.path().join("custom_ps2_selfheal.txt");
    let multi_paste = format!(
        "true\ncat <<'PS2_EOF' > \"{}\"\npasted-prefix-",
        ps2_out.to_string_lossy()
    );
    terminal_write(&mut client, &term2_id, multi_paste.as_bytes()).await;
    let _ = terminal_until(&mut client, &term2_id, &mut cursor2, "custom-ps2> ").await;
    let guarded_ps2 = ask(
        &mut client,
        Request::WriteTerminal {
            terminal_id: term2_id.clone(),
            data: b"\x05\x15cd -- '/tmp'\r".to_vec(),
            only_if_idle: Some(true),
        },
    )
    .await;
    assert!(
        matches!(&guarded_ps2, Response::Error { message, .. } if message.contains("TERMINAL_FOREGROUND_BUSY:")),
        "expected self-healed PS2 busy rejection, got {guarded_ps2:?}"
    );
    terminal_write(&mut client, &term2_id, b"done\nPS2_EOF\n").await;
    let ps2_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(text) = std::fs::read_to_string(&ps2_out)
            && !text.is_empty()
        {
            assert_eq!(text, "pasted-prefix-done\n");
            break;
        }
        assert!(
            Instant::now() < ps2_deadline,
            "self-healed PS2 heredoc did not finish"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // Verify redirected files (`>`, `2>`, `&>`, and `set -T` command substitution) contain zero OSC bytes,
    // and `$?` is preserved both at the prompt and inside the user's chained `DEBUG` trap.
    let redir_stdout = project_dir.path().join("bash_redir_stdout.txt");
    let redir_stderr = project_dir.path().join("bash_redir_stderr.txt");
    let redir_amp = project_dir.path().join("bash_redir_amp.txt");
    let redir_sub = project_dir.path().join("bash_redir_sub.txt");
    let redir_suite = format!(
        "printf 'EXACT_STDOUT\\n' > \"{}\" 2> \"{}\" && echo EXACT_AMP &> \"{}\" && set -T && __v=$(printf 'EXACT_SUB') && set +T && printf '%s\\n' \"$__v\" > \"{}\" && printf 'BASH_REDIR_OK\\n'\n",
        redir_stdout.to_string_lossy(),
        redir_stderr.to_string_lossy(),
        redir_amp.to_string_lossy(),
        redir_sub.to_string_lossy()
    );
    terminal_write(&mut client, &term2_id, redir_suite.as_bytes()).await;
    let _ = terminal_until(&mut client, &term2_id, &mut cursor2, "BASH_REDIR_OK\r\n").await;
    assert_eq!(std::fs::read(&redir_stdout).unwrap(), b"EXACT_STDOUT\n");
    assert_eq!(std::fs::read(&redir_stderr).unwrap(), b"");
    assert_eq!(std::fs::read(&redir_amp).unwrap(), b"EXACT_AMP\n");
    assert_eq!(std::fs::read(&redir_sub).unwrap(), b"EXACT_SUB\n");

    terminal_write(&mut client, &term2_id, b"(exit 42)\n").await;
    let _ = terminal_until(&mut client, &term2_id, &mut cursor2, "custom-ps1$ ").await;
    terminal_write(&mut client, &term2_id, b"printf 'EXIT_CODE:%d\\n' $?\n").await;
    let _ = terminal_until(&mut client, &term2_id, &mut cursor2, "EXIT_CODE:42\r\n").await;
    let dbg_text = std::fs::read_to_string(&user_dbg_log).unwrap_or_default();
    assert!(
        dbg_text.contains("USR_DBG:printf 'EXIT_CODE:%d\\n' $?:42\n"),
        "expected chained user DEBUG trap to observe command and $?=42, got:\n{dbg_text}"
    );

    // Stress back-to-back ordinary `read` immediately followed by `read -e` on macOS Bash 3.2
    // with BOTH a `.bash_profile` `DEBUG` trap (rounds 0..4) and a mid-session replaced `DEBUG` trap (rounds 4..8).
    for round in 0..8 {
        if round == 4 {
            let replace_trap = format!(
                "trap 'printf \"USR_DBG2:%s\\n\" \"$BASH_COMMAND\" >> \"{}\"' DEBUG && printf 'TRAP_REPLACED\\n'\n",
                user_dbg2_log.to_string_lossy()
            );
            terminal_write(&mut client, &term2_id, replace_trap.as_bytes()).await;
            let trap_out =
                terminal_until(&mut client, &term2_id, &mut cursor2, "TRAP_REPLACED\r\n").await;
            if !trap_out.contains("custom-ps1$ ") {
                let _ = terminal_until(&mut client, &term2_id, &mut cursor2, "custom-ps1$ ").await;
            }
        }
        let plain_out = project_dir.path().join(format!("plain_read_{round}.txt"));
        let rle_out = project_dir
            .path()
            .join(format!("readline_read_{round}.txt"));
        let plain_cmd = format!(
            "IFS= read -r plain_val; printf '%s\\n' \"$plain_val\" > \"{}\"\n",
            plain_out.to_string_lossy()
        );
        terminal_write(&mut client, &term2_id, plain_cmd.as_bytes()).await;
        tokio::time::sleep(Duration::from_millis(40)).await;
        terminal_write(
            &mut client,
            &term2_id,
            format!("plain-{round}\n").as_bytes(),
        )
        .await;
        let plain_deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if std::fs::read_to_string(&plain_out).is_ok_and(|s| !s.is_empty()) {
                break;
            }
            assert!(
                Instant::now() < plain_deadline,
                "plain read {round} timed out"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // Submit `read -e` immediately as soon as `plain_out` hits disk (before draining PTY prompt!).
        let rle_cmd = format!(
            "printf 'RLE_{round}_READY\\n'; IFS= read -e -r rle_val; printf '%s\\n' \"$rle_val\" > \"{}\"\n",
            rle_out.to_string_lossy()
        );
        terminal_write(&mut client, &term2_id, rle_cmd.as_bytes()).await;
        let _ = terminal_until(
            &mut client,
            &term2_id,
            &mut cursor2,
            &format!("RLE_{round}_READY\r\n"),
        )
        .await;
        let guarded_rle = ask(
            &mut client,
            Request::WriteTerminal {
                terminal_id: term2_id.clone(),
                data: b"\x05\x15cd -- '/tmp'\r".to_vec(),
                only_if_idle: Some(true),
            },
        )
        .await;
        assert!(
            matches!(&guarded_rle, Response::Error { message, .. } if message.contains("TERMINAL_FOREGROUND_BUSY:")),
            "round {round}: expected back-to-back Bash read -e busy rejection, got {guarded_rle:?}"
        );
        terminal_write(
            &mut client,
            &term2_id,
            format!("safe-rle-{round}\n").as_bytes(),
        )
        .await;
        let rle_deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Ok(text) = std::fs::read_to_string(&rle_out)
                && !text.is_empty()
            {
                assert_eq!(text, format!("safe-rle-{round}\n"));
                break;
            }
            assert!(Instant::now() < rle_deadline, "read -e {round} timed out");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    let dbg2_text = std::fs::read_to_string(&user_dbg2_log).unwrap_or_default();
    assert!(
        dbg2_text.contains("IFS= read -e -r rle_val"),
        "expected mid-session replaced DEBUG trap to remain active, got:\n{dbg2_text}"
    );

    ask(
        &mut client,
        Request::CloseTerminal {
            terminal_id: term2_id,
        },
    )
    .await;

    // Also verify 0ms immediate startup typeahead `read -e` (sent before Prompt #1 even renders)
    // AND `set -e` recoverable errors (`false || ...`, `false && ...`, `! true`) on a new terminal
    // with `.bash_profile` `DEBUG` trap enabled.
    let term3_id = uuid::Uuid::new_v4().to_string();
    assert!(matches!(
        ask(
            &mut client,
            Request::CreateTerminal {
                project_id: project_id.clone(),
                terminal_id: term3_id.clone(),
                cols: 80,
                rows: 24,
                session_id: None,
                repo_path: None,
                cwd: None,
            },
        )
        .await,
        Response::Terminal { .. }
    ));
    let mut cursor3 = 0.0;
    let startup_rle_out = project_dir.path().join("startup_typeahead_rle.txt");
    let startup_rle_cmd = format!(
        "printf 'STARTUP_RLE_READY\\n'; IFS= read -e -r st_val; printf '%s\\n' \"$st_val\" > \"{}\"\n",
        startup_rle_out.to_string_lossy()
    );
    terminal_write(&mut client, &term3_id, startup_rle_cmd.as_bytes()).await;
    let _ = terminal_until(
        &mut client,
        &term3_id,
        &mut cursor3,
        "STARTUP_RLE_READY\r\n",
    )
    .await;
    let guarded_startup = ask(
        &mut client,
        Request::WriteTerminal {
            terminal_id: term3_id.clone(),
            data: b"\x05\x15cd -- '/tmp'\r".to_vec(),
            only_if_idle: Some(true),
        },
    )
    .await;
    assert!(
        matches!(&guarded_startup, Response::Error { message, .. } if message.contains("TERMINAL_FOREGROUND_BUSY:")),
        "expected 0ms startup typeahead read -e busy rejection, got {guarded_startup:?}"
    );
    terminal_write(&mut client, &term3_id, b"startup-intact\n").await;
    let st_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(text) = std::fs::read_to_string(&startup_rle_out)
            && !text.is_empty()
        {
            assert_eq!(text, "startup-intact\n");
            break;
        }
        assert!(Instant::now() < st_deadline, "startup read -e timed out");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Ensure `term3_id` has settled back to `custom-ps1$ ` after startup `read -e`,
    // attach an appended user `PROMPT_COMMAND` hook alongside `.bash_profile`'s `DEBUG` trap,
    // and verify exact `$?` delivery under `set -e` (`(exit 23) || ...`, `(exit 19) && ...`,
    // `! true`) plus exit code `1` on unhandled `false`.
    let _ = terminal_until(&mut client, &term3_id, &mut cursor3, "custom-ps1$ ").await;
    let user_pc_log = project_dir.path().join("user_prompt_command.log");
    let setup_pc_cmd = format!(
        "user_pc() {{ printf 'USR_PC:%d\\n' \"$?\" >> \"{}\"; }}; PROMPT_COMMAND=\"$PROMPT_COMMAND; user_pc\"; set -e\n",
        user_pc_log.to_string_lossy()
    );
    terminal_write(&mut client, &term3_id, setup_pc_cmd.as_bytes()).await;
    let _ = terminal_until(&mut client, &term3_id, &mut cursor3, "custom-ps1$ ").await;

    terminal_write(
        &mut client,
        &term3_id,
        b"(exit 23) || printf 'BASH_SETE_OR:%d\\n' $?\n",
    )
    .await;
    let or_out = terminal_until(&mut client, &term3_id, &mut cursor3, "BASH_SETE_OR:23\r\n").await;
    if !or_out
        .split_once("BASH_SETE_OR:23\r\n")
        .is_some_and(|(_, tail)| tail.contains("custom-ps1$ "))
    {
        let _ = terminal_until(&mut client, &term3_id, &mut cursor3, "custom-ps1$ ").await;
    }

    terminal_write(&mut client, &term3_id, b"(exit 19) && echo UNREACHABLE\n").await;
    let and_out = terminal_until(&mut client, &term3_id, &mut cursor3, "custom-ps1$ ").await;
    assert!(!and_out.contains("\r\nUNREACHABLE\r\n"));

    terminal_write(
        &mut client,
        &term3_id,
        b"printf 'BASH_SETE_AFTER_PROMPT:%d\\n' $?\n",
    )
    .await;
    let after_prompt_out = terminal_until(
        &mut client,
        &term3_id,
        &mut cursor3,
        "BASH_SETE_AFTER_PROMPT:19\r\n",
    )
    .await;
    if !after_prompt_out
        .split_once("BASH_SETE_AFTER_PROMPT:19\r\n")
        .is_some_and(|(_, tail)| tail.contains("custom-ps1$ "))
    {
        let _ = terminal_until(&mut client, &term3_id, &mut cursor3, "custom-ps1$ ").await;
    }

    terminal_write(&mut client, &term3_id, b"! true\n").await;
    let _ = terminal_until(&mut client, &term3_id, &mut cursor3, "custom-ps1$ ").await;

    terminal_write(
        &mut client,
        &term3_id,
        b"printf 'BASH_SETE_AFTER_BANG:%d\\n' $?\n",
    )
    .await;
    let after_bang_out = terminal_until(
        &mut client,
        &term3_id,
        &mut cursor3,
        "BASH_SETE_AFTER_BANG:1\r\n",
    )
    .await;
    if !after_bang_out
        .split_once("BASH_SETE_AFTER_BANG:1\r\n")
        .is_some_and(|(_, tail)| tail.contains("custom-ps1$ "))
    {
        let _ = terminal_until(&mut client, &term3_id, &mut cursor3, "custom-ps1$ ").await;
    }

    let Response::Terminals { terminals: t3_list } = ask(
        &mut client,
        Request::Terminals {
            project_id: project_id.clone(),
        },
    )
    .await
    else {
        panic!("terminals");
    };
    assert!(
        !t3_list.iter().find(|t| t.id == term3_id).unwrap().exited,
        "terminal must stay open after recoverable errors under set -e"
    );

    let sete_dbg_text = std::fs::read_to_string(&user_dbg_log).unwrap_or_default();
    assert!(
        sete_dbg_text.contains("USR_DBG:printf 'BASH_SETE_OR:%d\\n' $?:23\n"),
        "expected chained DEBUG hook to observe $?=23 under set -e, got:\n{sete_dbg_text}"
    );
    assert!(
        sete_dbg_text.contains("USR_DBG:user_pc:19\n"),
        "expected DEBUG hook on user PROMPT_COMMAND to observe $?=19 under set -e, got:\n{sete_dbg_text}"
    );
    assert!(
        sete_dbg_text.contains("USR_DBG:printf 'BASH_SETE_AFTER_PROMPT:%d\\n' $?:19\n"),
        "expected next-prompt DEBUG hook to observe $?=19 under set -e, got:\n{sete_dbg_text}"
    );
    assert!(
        sete_dbg_text.contains("USR_DBG:user_pc:1\n")
            && sete_dbg_text.contains("USR_DBG:printf 'BASH_SETE_AFTER_BANG:%d\\n' $?:1\n"),
        "expected DEBUG hook to observe $?=1 after `! true` under set -e, got:\n{sete_dbg_text}"
    );
    let sete_pc_text = std::fs::read_to_string(&user_pc_log).unwrap_or_default();
    assert!(
        sete_pc_text.contains("USR_PC:19\n") && sete_pc_text.contains("USR_PC:1\n"),
        "expected user PROMPT_COMMAND hook to observe $?=19 and $?=1 under set -e, got:\n{sete_pc_text}"
    );

    // Genuine unhandled `false` under `set -e` must still exit with status 1.
    terminal_write(&mut client, &term3_id, b"false\n").await;
    let bash_exit_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let Response::TerminalOutput { terminal, next, .. } = ask(
            &mut client,
            Request::ReadTerminal {
                terminal_id: term3_id.clone(),
                after: cursor3,
            },
        )
        .await
        else {
            panic!("read_terminal");
        };
        cursor3 = next;
        if terminal.exited {
            assert_eq!(terminal.exit_code, Some(1));
            break;
        }
        assert!(
            Instant::now() < bash_exit_deadline,
            "bash did not exit 1 on unhandled false under set -e"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    ask(
        &mut client,
        Request::CloseTerminal {
            terminal_id: term3_id,
        },
    )
    .await;

    if Path::new("/bin/sh").exists() {
        let sh_dbg_log = project_dir.path().join("sh_user_debug.log");
        let sh_pc_log = project_dir.path().join("sh_user_pc.log");
        let sh_user_env = fake_home.path().join("user_sh_env.sh");
        std::fs::write(
            &sh_user_env,
            format!(
                "PS1='sh-test$ '\nif [ -n \"${{BASH_VERSION:-}}\" ]; then\n  sh_user_pc() {{ printf 'SH_PC:%d\\n' \"$?\" >> \"{}\"; }}\n  PROMPT_COMMAND='sh_user_pc'\n  trap 'printf \"SH_DBG:%s:%d\\n\" \"$BASH_COMMAND\" \"$?\" >> \"{}\"' DEBUG\nfi\n",
                sh_pc_log.to_string_lossy(),
                sh_dbg_log.to_string_lossy()
            ),
        )
        .unwrap();
        let sh_host = Host::start_with_environment(&[
            ("HOME", fake_home.path().as_os_str()),
            ("SHELL", std::ffi::OsStr::new("/bin/sh")),
            ("ENV", sh_user_env.as_os_str()),
        ])
        .await;
        let mut sh_client = sh_host.client().await;
        let sh_proj = terminal_project(&mut sh_client, project_dir.path()).await;
        let sh_term = uuid::Uuid::new_v4().to_string();
        assert!(matches!(
            ask(
                &mut sh_client,
                Request::CreateTerminal {
                    project_id: sh_proj,
                    terminal_id: sh_term.clone(),
                    cols: 80,
                    rows: 24,
                    session_id: None,
                    repo_path: None,
                    cwd: None,
                },
            )
            .await,
            Response::Terminal { .. }
        ));
        let mut sh_cursor = 0.0;
        let _ = terminal_until(&mut sh_client, &sh_term, &mut sh_cursor, "sh-test$ ").await;
        terminal_write(&mut sh_client, &sh_term, b"set -e\n").await;
        let _ = terminal_until(&mut sh_client, &sh_term, &mut sh_cursor, "sh-test$ ").await;
        terminal_write(
            &mut sh_client,
            &sh_term,
            b"(exit 23) || printf 'SH_SETE_OR:%d\\n' $?\n",
        )
        .await;
        let sh_or = terminal_until(
            &mut sh_client,
            &sh_term,
            &mut sh_cursor,
            "SH_SETE_OR:23\r\n",
        )
        .await;
        if !sh_or
            .split_once("SH_SETE_OR:23\r\n")
            .is_some_and(|(_, tail)| tail.contains("sh-test$ "))
        {
            let _ = terminal_until(&mut sh_client, &sh_term, &mut sh_cursor, "sh-test$ ").await;
        }
        terminal_write(&mut sh_client, &sh_term, b"(exit 19) && echo UNREACHABLE\n").await;
        let sh_and = terminal_until(&mut sh_client, &sh_term, &mut sh_cursor, "sh-test$ ").await;
        assert!(!sh_and.contains("\r\nUNREACHABLE\r\n"));
        terminal_write(
            &mut sh_client,
            &sh_term,
            b"printf 'SH_SETE_AFTER_PROMPT:%d\\n' $?\n",
        )
        .await;
        let sh_after = terminal_until(
            &mut sh_client,
            &sh_term,
            &mut sh_cursor,
            "SH_SETE_AFTER_PROMPT:19\r\n",
        )
        .await;
        if !sh_after
            .split_once("SH_SETE_AFTER_PROMPT:19\r\n")
            .is_some_and(|(_, tail)| tail.contains("sh-test$ "))
        {
            let _ = terminal_until(&mut sh_client, &sh_term, &mut sh_cursor, "sh-test$ ").await;
        }
        if let Ok(sh_dbg) = std::fs::read_to_string(&sh_dbg_log)
            && !sh_dbg.is_empty()
        {
            assert!(
                sh_dbg.contains("SH_DBG:printf 'SH_SETE_OR:%d\\n' $?:23\n")
                    && sh_dbg.contains("SH_DBG:sh_user_pc:19\n")
                    && sh_dbg.contains("SH_DBG:printf 'SH_SETE_AFTER_PROMPT:%d\\n' $?:19\n"),
                "expected Bash-backed /bin/sh DEBUG hook to receive exact $? under set -e, got:\n{sh_dbg}"
            );
            let sh_pc = std::fs::read_to_string(&sh_pc_log).unwrap_or_default();
            assert!(
                sh_pc.contains("SH_PC:19\n"),
                "expected Bash-backed /bin/sh PROMPT_COMMAND to receive $?=19 under set -e, got:\n{sh_pc}"
            );
        }
        terminal_write(&mut sh_client, &sh_term, b"false\n").await;
        let sh_exit_deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let Response::TerminalOutput { terminal, next, .. } = ask(
                &mut sh_client,
                Request::ReadTerminal {
                    terminal_id: sh_term.clone(),
                    after: sh_cursor,
                },
            )
            .await
            else {
                panic!("read_terminal");
            };
            sh_cursor = next;
            if terminal.exited {
                assert_eq!(terminal.exit_code, Some(1));
                break;
            }
            assert!(
                Instant::now() < sh_exit_deadline,
                "/bin/sh did not exit 1 on unhandled false under set -e"
            );
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        ask(
            &mut sh_client,
            Request::CloseTerminal {
                terminal_id: sh_term,
            },
        )
        .await;
    }

    if Path::new("/bin/zsh").exists() {
        let zsh_precmd_log = project_dir.path().join("zsh_user_precmd.log");
        std::fs::write(
            fake_home.path().join(".zshrc"),
            format!(
                "PROMPT='zsh-test%% '\nzsh_user_precmd() {{ printf 'ZSH_PRECMD:%d\\n' \"$?\" >> \"{}\"; }}\nprecmd_functions+=(zsh_user_precmd)\n",
                zsh_precmd_log.to_string_lossy()
            ),
        )
        .unwrap();
        let zsh_host = Host::start_with_environment(&[
            ("HOME", fake_home.path().as_os_str()),
            ("SHELL", std::ffi::OsStr::new("/bin/zsh")),
        ])
        .await;
        let mut zsh_client = zsh_host.client().await;
        let zsh_proj = terminal_project(&mut zsh_client, project_dir.path()).await;
        let zsh_term = uuid::Uuid::new_v4().to_string();
        assert!(matches!(
            ask(
                &mut zsh_client,
                Request::CreateTerminal {
                    project_id: zsh_proj,
                    terminal_id: zsh_term.clone(),
                    cols: 80,
                    rows: 24,
                    session_id: None,
                    repo_path: None,
                    cwd: None,
                },
            )
            .await,
            Response::Terminal { .. }
        ));
        let mut zsh_cursor = 0.0;
        let _ = terminal_until(&mut zsh_client, &zsh_term, &mut zsh_cursor, "zsh-test% ").await;
        let zsh_after_cmd = format!(
            "zsh_user_precmd_after() {{ printf 'ZSH_PRECMD_AFTER:%d\\n' \"$?\" >> \"{}\"; }}; precmd_functions+=(zsh_user_precmd_after); set -e\n",
            zsh_precmd_log.to_string_lossy()
        );
        terminal_write(&mut zsh_client, &zsh_term, zsh_after_cmd.as_bytes()).await;
        let _ = terminal_until(&mut zsh_client, &zsh_term, &mut zsh_cursor, "zsh-test% ").await;
        terminal_write(
            &mut zsh_client,
            &zsh_term,
            b"(exit 23) || printf 'ZSH_SETE_OR:%d\\n' $?\n",
        )
        .await;
        let zsh_or = terminal_until(
            &mut zsh_client,
            &zsh_term,
            &mut zsh_cursor,
            "ZSH_SETE_OR:23\r\n",
        )
        .await;
        if !zsh_or
            .split_once("ZSH_SETE_OR:23\r\n")
            .is_some_and(|(_, tail)| tail.contains("zsh-test% "))
        {
            let _ = terminal_until(&mut zsh_client, &zsh_term, &mut zsh_cursor, "zsh-test% ").await;
        }
        terminal_write(
            &mut zsh_client,
            &zsh_term,
            b"(exit 19) && echo UNREACHABLE\n",
        )
        .await;
        let zsh_and =
            terminal_until(&mut zsh_client, &zsh_term, &mut zsh_cursor, "zsh-test% ").await;
        assert!(!zsh_and.contains("\r\nUNREACHABLE\r\n"));
        terminal_write(
            &mut zsh_client,
            &zsh_term,
            b"printf 'ZSH_SETE_AFTER_PROMPT:%d\\n' $?\n",
        )
        .await;
        let zsh_after = terminal_until(
            &mut zsh_client,
            &zsh_term,
            &mut zsh_cursor,
            "ZSH_SETE_AFTER_PROMPT:19\r\n",
        )
        .await;
        if !zsh_after
            .split_once("ZSH_SETE_AFTER_PROMPT:19\r\n")
            .is_some_and(|(_, tail)| tail.contains("zsh-test% "))
        {
            let _ = terminal_until(&mut zsh_client, &zsh_term, &mut zsh_cursor, "zsh-test% ").await;
        }
        let zsh_precmd_text = std::fs::read_to_string(&zsh_precmd_log).unwrap_or_default();
        assert!(
            zsh_precmd_text.contains("ZSH_PRECMD:19\n")
                && zsh_precmd_text.contains("ZSH_PRECMD_AFTER:19\n"),
            "expected user zsh precmd hooks before and after __latte_precmd to observe $?=19 under set -e, got:\n{zsh_precmd_text}"
        );
        terminal_write(&mut zsh_client, &zsh_term, b"false\n").await;
        let zsh_exit_deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let Response::TerminalOutput { terminal, next, .. } = ask(
                &mut zsh_client,
                Request::ReadTerminal {
                    terminal_id: zsh_term.clone(),
                    after: zsh_cursor,
                },
            )
            .await
            else {
                panic!("read_terminal");
            };
            zsh_cursor = next;
            if terminal.exited {
                assert_eq!(terminal.exit_code, Some(1));
                break;
            }
            assert!(
                Instant::now() < zsh_exit_deadline,
                "zsh did not exit 1 on unhandled false under set -e"
            );
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        ask(
            &mut zsh_client,
            Request::CloseTerminal {
                terminal_id: zsh_term,
            },
        )
        .await;
    }
}

async fn drain_terminal_until(
    client: &mut Client,
    terminal_id: &str,
    cursor: &mut f64,
    emulator: &mut latte_term_test::TerminalEmulator,
    case_id: &str,
    timeout: Duration,
    mut predicate: impl FnMut(
        &latte_term_test::TerminalScreen,
        &continue_protocol::TerminalInfo,
    ) -> bool,
) -> continue_protocol::TerminalInfo {
    let deadline = Instant::now() + timeout;
    loop {
        match ask(
            client,
            Request::ReadTerminal {
                terminal_id: terminal_id.to_owned(),
                after: *cursor,
            },
        )
        .await
        {
            Response::TerminalOutput {
                terminal,
                data,
                next,
                has_more,
                ..
            } => {
                *cursor = next;
                if !data.is_empty() {
                    emulator.process(&data);
                }
                let screen = emulator.screen();
                if predicate(&screen, &terminal) {
                    return terminal;
                }
                if !has_more {
                    if Instant::now() >= deadline {
                        let _ = latte_term_test::maybe_write_failure_svg(
                            case_id,
                            &screen,
                            latte_term_test::ThemePreset::ContinueDark,
                        );
                        panic!(
                            "terminal predicate timed out for {case_id}; exited={} code={:?}\n{}",
                            terminal.exited,
                            terminal.exit_code,
                            screen.frame_dump()
                        );
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            }
            other => panic!("unexpected terminal read response: {other:?}"),
        }
    }
}

#[tokio::test]
async fn terminal_tui_alt_screen_truecolor_modes_input_resize_and_clean_restore() {
    use latte_term_test::{
        CellStyle, TerminalColor, TerminalEmulator, ThemePreset, input, render_screen_svg,
    };

    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let project_id = terminal_project(&mut client, project.path()).await;

    let tui_script = project.path().join("tui_fixture.py");
    std::fs::write(
        &tui_script,
        r#"import os, re, select, signal, sys, termios, tty

fd = sys.stdin.fileno()
old_attrs = termios.tcgetattr(fd)
resized = False
state = {"paste": "", "mouse": ""}

def on_winch(_signum, _frame):
    global resized
    resized = True

def render():
    sz = os.get_terminal_size(fd)
    buf = [
        "\x1b[2J\x1b[1;1H",
        "\x1b[1;3;38;2;200;168;130mCONTINUE TUI\x1b[0m",
        f"\x1b[2;1H终端渲染🚀 SIZE:{sz.columns}x{sz.lines}",
        *[f"\x1b[{r};21H│" for r in range(3, max(6, sz.lines - 1))],
        f"\x1b[3;1HPASTE:{state['paste']}",
        f"\x1b[4;1HMOUSE:{state['mouse']}",
    ]
    os.write(1, "".join(buf).encode("utf-8"))

signal.signal(signal.SIGWINCH, on_winch)
try:
    tty.setraw(fd)
    os.write(1, b"\x1b[?1049h\x1b[?1000h\x1b[?1006h\x1b[?2004h\x1b[>1u")
    render()
    pending = ""
    while True:
        if resized:
            resized = False
            render()
        rlist, _, _ = select.select([fd], [], [], 0.05)
        if not rlist:
            continue
        chunk = os.read(fd, 4096)
        if not chunk:
            break
        pending += chunk.decode("utf-8", errors="ignore")
        changed = False
        paste_match = re.search(r"\x1b\[200~(.*?)\x1b\[201~", pending, re.S)
        if paste_match:
            state["paste"] = paste_match.group(1)
            pending = pending[paste_match.end():]
            changed = True
        mouse_match = re.search(r"\x1b\[<0;(\d+);(\d+)M", pending)
        if mouse_match:
            state["mouse"] = f"{mouse_match.group(1)},{mouse_match.group(2)}"
            pending = pending[mouse_match.end():]
            changed = True
        if "\x1b[113u" in pending:
            break
        if changed:
            render()
finally:
    os.write(1, b"\x1b[<u\x1b[?2004l\x1b[?1006l\x1b[?1000l\x1b[?1049l")
    termios.tcsetattr(fd, termios.TCSADRAIN, old_attrs)
"#,
    )
    .unwrap();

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

    let mut cursor = 0.0;
    let mut emulator = TerminalEmulator::new(24, 80);
    terminal_write(
        &mut client,
        &id,
        format!("exec python3 {}\n", tui_script.display()).as_bytes(),
    )
    .await;

    drain_terminal_until(
        &mut client,
        &id,
        &mut cursor,
        &mut emulator,
        "tui-initial-render",
        Duration::from_secs(8),
        |screen, _| {
            screen.is_alternate_screen()
                && screen.contains("CONTINUE TUI")
                && screen.contains("SIZE:80x24")
        },
    )
    .await;

    let screen = emulator.screen();
    assert!(screen.bracketed_paste_enabled());
    assert_eq!(emulator.modes().kitty_depth(), 1);
    assert!(screen.contains("终端渲染🚀"));
    assert!(
        screen.vertical_rule_columns("│").contains(&20),
        "expected vertical split rule at col 20:\n{}",
        screen.frame_dump()
    );
    let (row, col, header_styles) = screen
        .find_styled("CONTINUE TUI")
        .expect("styled header visible");
    assert_eq!((row, col), (0, 0));
    assert_eq!(
        header_styles[0],
        CellStyle {
            fg: TerminalColor::Rgb {
                r: 200,
                g: 168,
                b: 130,
            },
            bg: TerminalColor::Default,
            bold: true,
            dim: false,
            italic: true,
            underline: false,
            inverse: false,
        }
    );

    // Resize the server PTY and emulator together; SIGWINCH must trigger a live repaint.
    assert!(matches!(
        ask(
            &mut client,
            Request::ResizeTerminal {
                terminal_id: id.clone(),
                cols: 96,
                rows: 28,
            }
        )
        .await,
        Response::Ok
    ));
    emulator.resize(28, 96);
    drain_terminal_until(
        &mut client,
        &id,
        &mut cursor,
        &mut emulator,
        "tui-resize-repaint",
        Duration::from_secs(5),
        |screen, _| screen.contains("SIZE:96x28"),
    )
    .await;

    // Exercise bracketed paste and SGR 1006 mouse clicks encoded by latte-term-test.
    terminal_write(&mut client, &id, &input::bracketed_paste("hello-paste")).await;
    drain_terminal_until(
        &mut client,
        &id,
        &mut cursor,
        &mut emulator,
        "tui-bracketed-paste",
        Duration::from_secs(5),
        |screen, _| screen.contains("PASTE:hello-paste"),
    )
    .await;

    terminal_write(&mut client, &id, &input::sgr_mouse_click(5, 2)).await;
    drain_terminal_until(
        &mut client,
        &id,
        &mut cursor,
        &mut emulator,
        "tui-sgr-mouse",
        Duration::from_secs(5),
        |screen, _| screen.contains("MOUSE:6,3"),
    )
    .await;

    // Quit using Kitty CSI-u 'q' and confirm paired mode restoration + clean exit.
    terminal_write(&mut client, &id, &input::kitty_key(113, 0)).await;
    let final_info = drain_terminal_until(
        &mut client,
        &id,
        &mut cursor,
        &mut emulator,
        "tui-clean-exit",
        Duration::from_secs(5),
        |_, info| info.exited,
    )
    .await;
    assert_eq!(final_info.exit_code, Some(0));
    emulator
        .modes()
        .assert_restored(&[1000, 1006, 1049, 2004])
        .expect("all tracked DEC private modes and Kitty stack restored on clean exit");
    assert_eq!(emulator.modes().kitty_depth(), 0);

    let pre_exit = emulator
        .last_alt_screen()
        .expect("emulator captured alternate-screen snapshot before ?1049l");
    assert!(pre_exit.contains("SIZE:96x28"));
    assert!(pre_exit.contains("PASTE:hello-paste"));
    assert!(pre_exit.contains("MOUSE:6,3"));
    let svg = render_screen_svg(pre_exit, ThemePreset::ContinueDark, Some("tui"));
    assert!(svg.starts_with("<svg "));
    assert!(svg.contains("#161514"));
    assert!(svg.contains("#c8a882"));

    assert!(matches!(
        ask(&mut client, Request::CloseTerminal { terminal_id: id }).await,
        Response::Ok
    ));
}

#[tokio::test]
async fn terminal_tui_reconnect_cursor_continuity_and_ring_truncation_recovery() {
    use latte_term_test::{TerminalColor, TerminalEmulator};

    let host = Host::start().await;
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

    let mut cursor = 0.0;
    let mut emulator = TerminalEmulator::new(24, 80);
    // Switch to plain POSIX /bin/sh with echo disabled so interactive line editors
    // (such as zsh ZLE on macOS) do not re-enable echo and paint command text onto the screen.
    terminal_write(
        &mut client,
        &id,
        b"exec /bin/sh -c 'stty -echo; printf \"READY:%s\\r\\n\" ok; while IFS= read -r line; do eval \"$line\"; done'\n",
    )
    .await;
    drain_terminal_until(
        &mut client,
        &id,
        &mut cursor,
        &mut emulator,
        "tui-echo-off",
        Duration::from_secs(5),
        |screen, _| screen.contains("READY:ok"),
    )
    .await;
    terminal_write(
        &mut client,
        &id,
        b"printf '\\033[2J\\033[1;1H\\033[38;2;129;199;132mSTAGE-1\\033[0m\\r\\n'\n",
    )
    .await;
    drain_terminal_until(
        &mut client,
        &id,
        &mut cursor,
        &mut emulator,
        "tui-stage-1",
        Duration::from_secs(5),
        |screen, _| screen.contains("STAGE-1"),
    )
    .await;
    let (_, _, stage1_styles) = emulator
        .screen()
        .find_styled("STAGE-1")
        .expect("STAGE-1 styled");
    assert_eq!(
        stage1_styles[0].fg,
        TerminalColor::Rgb {
            r: 129,
            g: 199,
            b: 132,
        }
    );

    // Drop the client connection, reconnect, and keep streaming into the same VT screen.
    drop(client);
    let mut client = host.client().await;
    terminal_write(
        &mut client,
        &id,
        b"printf '\\033[38;2;100;181;246mSTAGE-2\\033[0m\\r\\n'\n",
    )
    .await;
    drain_terminal_until(
        &mut client,
        &id,
        &mut cursor,
        &mut emulator,
        "tui-stage-2",
        Duration::from_secs(5),
        |screen, _| screen.contains("STAGE-1") && screen.contains("STAGE-2"),
    )
    .await;
    let (_, _, stage2_styles) = emulator
        .screen()
        .find_styled("STAGE-2")
        .expect("STAGE-2 styled");
    assert_eq!(
        stage2_styles[0].fg,
        TerminalColor::Rgb {
            r: 100,
            g: 181,
            b: 246,
        }
    );

    // Overflow the 1 MiB server ring buffer without draining, then verify `truncated == true`
    // is reported and subsequent terminal output remains cleanly renderable.
    let stale_cursor = cursor;
    let burst_done = project.path().join("burst.done");
    let burst_script = project.path().join("burst.py");
    std::fs::write(
        &burst_script,
        format!(
            "import os, pathlib\nchunk = b'X' * 65536\nfor _ in range(18):\n    view = memoryview(chunk)\n    sent = 0\n    while sent < len(chunk):\n        sent += os.write(1, view[sent:])\npathlib.Path({:?}).write_text('ok')\n",
            burst_done.to_str().unwrap()
        ),
    )
    .unwrap();
    terminal_write(
        &mut client,
        &id,
        format!("python3 {}\n", burst_script.display()).as_bytes(),
    )
    .await;
    let deadline = Instant::now() + Duration::from_secs(25);
    while !burst_done.exists() {
        if Instant::now() >= deadline {
            let sample = ask(
                &mut client,
                Request::ReadTerminal {
                    terminal_id: id.clone(),
                    after: cursor,
                },
            )
            .await;
            panic!("ring burst timed out; sample={sample:?}");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let mut saw_lost = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match ask(
            &mut client,
            Request::ReadTerminal {
                terminal_id: id.clone(),
                after: cursor,
            },
        )
        .await
        {
            Response::TerminalOutput {
                next,
                has_more,
                truncated,
                ..
            } => {
                if truncated {
                    saw_lost = true;
                }
                cursor = next;
                if !has_more {
                    break;
                }
            }
            other => panic!("unexpected post-burst read: {other:?}"),
        }
        assert!(Instant::now() < deadline, "drain after burst timed out");
    }
    assert!(
        saw_lost,
        "reading from stale cursor {stale_cursor} after >1 MiB burst must report lost=true"
    );

    let mut post_overflow = TerminalEmulator::new(24, 80);
    terminal_write(
        &mut client,
        &id,
        b"printf '\\033[2J\\033[1;1H\\033[38;2;224;183;124mRECOVERY-OK\\033[0m\\r\\n'\n",
    )
    .await;
    drain_terminal_until(
        &mut client,
        &id,
        &mut cursor,
        &mut post_overflow,
        "tui-post-overflow",
        Duration::from_secs(5),
        |screen, _| screen.contains("RECOVERY-OK"),
    )
    .await;
    let (_, _, rec_styles) = post_overflow
        .screen()
        .find_styled("RECOVERY-OK")
        .expect("RECOVERY-OK styled");
    assert_eq!(
        rec_styles[0].fg,
        TerminalColor::Rgb {
            r: 224,
            g: 183,
            b: 124,
        }
    );

    assert!(matches!(
        ask(&mut client, Request::CloseTerminal { terminal_id: id }).await,
        Response::Ok
    ));
}
