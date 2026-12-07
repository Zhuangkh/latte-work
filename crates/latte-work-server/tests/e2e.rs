//! Final-binary tests: real daemon, real socket/bridge, deterministic native processes.
#![cfg(unix)]
#[path = "support/codex.rs"]
mod codex_e2e;
#[path = "support/cursor.rs"]
mod cursor_e2e;
#[path = "support/environment.rs"]
mod environment_e2e;
#[path = "support/fixture_bridge.rs"]
mod fixture_bridge;
#[path = "support/opencode.rs"]
mod opencode_e2e;
#[path = "support/peer_sessions.rs"]
mod peer_sessions_e2e;
#[path = "support/prediction_admission.rs"]
mod prediction_admission_e2e;
#[path = "support/prediction_reads.rs"]
mod prediction_reads_e2e;
#[path = "support/predictions.rs"]
mod predictions_e2e;
#[path = "support/side_chat.rs"]
mod side_chat_e2e;
#[path = "support/ssh.rs"]
mod ssh_e2e;
#[path = "support/titles.rs"]
mod titles_e2e;
#[path = "support/traex.rs"]
mod traex_e2e;
use latte_work_client::Client;
use latte_work_platform::ipc::{self, Endpoint};
use latte_work_protocol::{EventKind, Request, Response, Status, VERSION};
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
struct Host {
    directory: tempfile::TempDir,
    process: Child,
    environment: Vec<(std::ffi::OsString, std::ffi::OsString)>,
}
fn private_state_directory(prefix: &str) -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::Builder::new()
        .prefix(prefix)
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .unwrap();
    Endpoint::open(directory.path())
        .expect("fixture state directory must be private before startup");
    directory
}
impl Host {
    async fn start() -> Self {
        Self::start_with_environment(&[]).await
    }
    async fn start_with_environment(env: &[(&str, &std::ffi::OsStr)]) -> Self {
        let directory = private_state_directory("lw-");
        fixture_bridge::prepare(
            directory.path(),
            env,
            Path::new(env!("CARGO_BIN_EXE_latte-continue-server")),
        );
        let process = Self::spawn(directory.path(), env);
        let environment = env
            .iter()
            .map(|(key, value)| ((*key).into(), (*value).to_owned()))
            .collect();
        let host = Self {
            directory,
            process,
            environment,
        };
        host.wait_ready().await;
        host
    }
    fn spawn(directory: &Path, env: &[(&str, &std::ffi::OsStr)]) -> Child {
        Self::spawn_with_removed_environment(directory, env, &[])
    }
    fn spawn_with_removed_environment(
        directory: &Path,
        env: &[(&str, &std::ffi::OsStr)],
        removed: &[&str],
    ) -> Child {
        Self::spawn_binary(
            Path::new(env!("CARGO_BIN_EXE_latte-continue-server")),
            directory,
            env,
            removed,
        )
    }
    fn spawn_binary(
        binary: &Path,
        directory: &Path,
        env: &[(&str, &std::ffi::OsStr)],
        removed: &[&str],
    ) -> Child {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude.py");
        let mut command = Command::new(binary);
        command
            .env("LATTE_WORK_AGENT_ENV", "inherit")
            .arg("serve")
            .arg("--state-dir")
            .arg(directory)
            .env("LATTE_WORK_CLAUDE", fixture)
            .env(
                "LATTE_WORK_TRAEX",
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/traex.py"),
            )
            .env(
                "LATTE_WORK_CODEX",
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/codex.py"),
            )
            .env(
                "LATTE_WORK_OPENCODE",
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/opencode.py"),
            )
            .env(
                "LATTE_WORK_CURSOR",
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cursor.py"),
            )
            .env("CLAUDE_CONFIG_DIR", directory.join("claude-config"))
            .envs(env.iter().copied());
        for name in removed {
            command.env_remove(name);
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }
    async fn wait_ready(&self) {
        wait_ready(self.directory.path(), Duration::from_secs(10)).await;
    }
    async fn wait_for_successful_exit(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self.process.try_wait().unwrap() {
                assert!(status.success(), "upgrade daemon exit: {status}");
                return;
            }
            assert!(Instant::now() < deadline, "upgrade daemon did not exit");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    async fn restart_after_upgrade(&mut self) {
        self.wait_for_successful_exit().await;
        self.process = Self::spawn(
            self.directory.path(),
            &self
                .environment
                .iter()
                .map(|(key, value)| (key.to_str().unwrap(), value.as_os_str()))
                .collect::<Vec<_>>(),
        );
        wait_ready(self.directory.path(), Duration::from_secs(10)).await;
    }
    async fn client(&self) -> Client {
        let bridge = fixture_bridge::prepare(
            self.directory.path(),
            &[],
            Path::new(env!("CARGO_BIN_EXE_latte-continue-server")),
        );
        Client::local(&bridge, Some(self.directory.path()))
            .await
            .unwrap()
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        let _ = kill(Pid::from_raw(self.process.id() as i32), Signal::SIGINT);
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.process.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}
/// Readiness requires a protocol response, not merely an OS listener created before probes finish.
async fn wait_ready(path: &Path, timeout: Duration) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    tokio::time::timeout(timeout, async {
        loop {
            let attempt = async {
                let endpoint = Endpoint::open(path)?;
                let mut stream = endpoint.connect(Duration::from_secs(1)).await?;
                stream
                    .write_all(
                        format!("{{\"method\":\"hello\",\"version\":{VERSION}}}\n").as_bytes(),
                    )
                    .await?;
                let mut bytes = Vec::new();
                loop {
                    let byte = stream.read_u8().await?;
                    if byte == b'\n' {
                        break;
                    }
                    assert!(bytes.len() < 64 * 1024, "readiness response too large");
                    bytes.push(byte);
                }
                let response: Response = serde_json::from_slice(&bytes).unwrap();
                assert!(
                    matches!(
                        response,
                        Response::Hello {
                            version: VERSION,
                            ..
                        }
                    ),
                    "{response:?}"
                );
                Ok::<(), std::io::Error>(())
            }
            .await;
            match attempt {
                Ok(()) => break,
                Err(error) if ipc::daemon_absent(&error) => {
                    tokio::time::sleep(Duration::from_millis(20)).await
                }
                Err(error) => panic!("readiness failed: {error}"),
            }
        }
    })
    .await
    .expect("server readiness timeout");
}

async fn ask(c: &mut Client, r: Request) -> Response {
    c.request(r).await.unwrap()
}
#[tokio::test]
async fn recent_sessions_page_across_projects_with_live_evidence() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let roots = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let mut projects = Vec::new();
    for root in &roots {
        let Response::Project { project } = ask(
            &mut client,
            Request::AddProject {
                path: root.path().to_string_lossy().into_owned(),
                name: None,
            },
        )
        .await
        else {
            panic!("project response")
        };
        projects.push(project);
    }
    let mut ids = std::collections::HashSet::new();
    for n in 0..102 {
        let Response::Session { session } = ask(
            &mut client,
            Request::CreateSession {
                project_id: projects[n % 2].id.clone(),
                agent: "claude".into(),
            },
        )
        .await
        else {
            panic!("session response")
        };
        ids.insert(session.id);
    }
    let Response::RecentSessions { sessions, next } =
        ask(&mut client, Request::RecentSessions { before: None }).await
    else {
        panic!("recent response")
    };
    assert_eq!(sessions.len(), 100);
    assert!(
        sessions
            .iter()
            .all(|row| row.session.agent_session_open == Some(false)
                && row.session.agent_session_busy == Some(false))
    );
    assert!(
        sessions
            .iter()
            .any(|row| row.session.project_id == projects[0].id)
    );
    assert!(
        sessions
            .iter()
            .any(|row| row.session.project_id == projects[1].id)
    );
    let Response::RecentSessions {
        sessions: older,
        next: end,
    } = ask(&mut client, Request::RecentSessions { before: next }).await
    else {
        panic!("older response")
    };
    assert_eq!(older.len(), 2);
    assert!(end.is_none());
    let loaded: std::collections::HashSet<_> = sessions
        .iter()
        .chain(older.iter())
        .map(|row| row.session.id.clone())
        .collect();
    assert_eq!(loaded, ids);
    let id = sessions[0].session.id.clone();
    ask(
        &mut client,
        Request::ArchiveSession {
            session_id: id.clone(),
            archived: true,
        },
    )
    .await;
    let Response::RecentSessions { sessions, .. } =
        ask(&mut client, Request::RecentSessions { before: None }).await
    else {
        panic!("recent response")
    };
    assert!(!sessions.iter().any(|row| row.session.id == id));
}
#[tokio::test]
async fn browse_before_registration_and_named_projects_are_host_scoped() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let folder = project.path().join("中文 project");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(project.path().join("not-a-folder.txt"), "private").unwrap();
    let root = project.path().canonicalize().unwrap();
    match ask(
        &mut client,
        Request::BrowseDirectories {
            path: Some(root.to_string_lossy().into_owned()),
        },
    )
    .await
    {
        Response::Directories {
            path,
            entries,
            truncated,
            ..
        } => {
            assert_eq!(path, root.to_string_lossy());
            assert!(!truncated);
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].name, "中文 project");
            assert!(entries[0].directory);
        }
        other => panic!("{other:?}"),
    }
    for path in ["relative", "/missing-latte-work-test-directory"] {
        assert!(matches!(
            ask(
                &mut client,
                Request::BrowseDirectories {
                    path: Some(path.into())
                }
            )
            .await,
            Response::Error { .. }
        ));
    }
    let id = match ask(
        &mut client,
        Request::AddProject {
            path: folder.to_string_lossy().into_owned(),
            name: Some(" 自定义名称 ".into()),
        },
    )
    .await
    {
        Response::Project { project } => {
            assert_eq!(project.name, "自定义名称");
            project.id
        }
        other => panic!("{other:?}"),
    };
    let mut reconnect = host.client().await;
    assert!(
        matches!(ask(&mut reconnect, Request::Projects).await, Response::Projects { projects } if projects.len() == 1 && projects[0].id == id && projects[0].name == "自定义名称")
    );
    let other_host = Host::start().await;
    let mut other = other_host.client().await;
    assert!(
        matches!(ask(&mut other, Request::Projects).await, Response::Projects { projects } if projects.is_empty())
    );
}
async fn session(c: &mut Client, path: &Path) -> String {
    let p = match ask(
        c,
        Request::AddProject {
            path: path.to_string_lossy().into_owned(),
            name: None,
        },
    )
    .await
    {
        Response::Project { project } => project.id,
        r => panic!("{r:?}"),
    };
    match ask(
        c,
        Request::CreateSession {
            project_id: p,
            agent: "claude".into(),
        },
    )
    .await
    {
        Response::Session { session } => session.id,
        r => panic!("{r:?}"),
    }
}
async fn wait(c: &mut Client, id: &str, status: Status) -> Vec<latte_work_protocol::Event> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match ask(
            c,
            Request::Poll {
                session_id: id.into(),
                after: 0.0,
            },
        )
        .await
        {
            Response::Events {
                session, events, ..
            } if session.status == status => return events,
            Response::Events {
                session, events, ..
            } => assert!(
                Instant::now() < deadline,
                "expected {status:?}, got {:?}: {:?}",
                session.status,
                events
                    .iter()
                    .rev()
                    .find(|event| matches!(event.event, EventKind::State { .. }))
            ),
            r => panic!("{r:?}"),
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
fn permission(events: &[latte_work_protocol::Event]) -> String {
    events
        .iter()
        .rev()
        .find_map(|e| {
            if let EventKind::Approval { request_id, .. } = &e.event {
                Some(request_id.clone())
            } else {
                None
            }
        })
        .unwrap()
}
async fn send(c: &mut Client, id: &str, request: &str, text: &str) -> Response {
    ask(
        c,
        Request::Send {
            permission_mode: None,
            provider: None,
            session_id: id.into(),
            request_id: request.into(),
            text: text.into(),
            model: None,
            effort: None,
        },
    )
    .await
}
#[tokio::test]
async fn singleton_multi_client_reconnect_approval_dedup_and_resume() {
    let host = Host::start().await;
    let mut a = host.client().await;
    let mut b = host.client().await;
    let hello = |r| match r {
        Response::Hello { server_id, .. } => server_id,
        r => panic!("{r:?}"),
    };
    assert_eq!(
        hello(ask(&mut a, Request::Hello { version: VERSION }).await),
        hello(ask(&mut b, Request::Hello { version: VERSION }).await)
    );
    let status = Command::new(env!("CARGO_BIN_EXE_latte-continue-server"))
        .args(["serve", "--state-dir"])
        .arg(host.directory.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success());
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut a, project.path()).await;
    assert!(matches!(
        send(&mut a, &id, "request-1", "approve").await,
        Response::Accepted { duplicate: false }
    ));
    wait(&mut a, &id, Status::Waiting).await;
    drop(a);
    let events = wait(&mut b, &id, Status::Waiting).await;
    let approval_id = permission(&events);
    assert!(
        events
            .iter()
            .any(|e| matches!(e.event, EventKind::Approval { .. }))
    );
    assert!(matches!(
        send(&mut b, &id, "request-1", "approve").await,
        Response::Accepted { duplicate: true }
    ));
    assert!(matches!(
        ask(
            &mut b,
            Request::Approve {
                session_id: id.clone(),
                request_id: "wrong".into(),
                allow: true
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(!project.path().join("approved.txt").exists());
    assert!(matches!(
        ask(
            &mut b,
            Request::Approve {
                session_id: id.clone(),
                request_id: approval_id.clone(),
                allow: true
            }
        )
        .await,
        Response::Ok
    ));
    wait(&mut b, &id, Status::Completed).await;
    assert_eq!(
        std::fs::read_to_string(project.path().join("approved.txt")).unwrap(),
        "approved"
    );
    assert!(matches!(
        ask(
            &mut b,
            Request::Approve {
                session_id: id.clone(),
                request_id: approval_id.clone(),
                allow: true
            }
        )
        .await,
        Response::Error { .. }
    ));
    send(&mut b, &id, "request-2", "hello").await;
    let events = wait(&mut b, &id, Status::Completed).await;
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
    assert_eq!(text, "resumed:你好");
    let cursor = events.last().unwrap().seq;
    assert!(
        matches!(ask(&mut b,Request::Poll{session_id:id,after:cursor}).await,Response::Events{events,..} if events.is_empty())
    );
}
#[tokio::test]
async fn session_annotations_reach_native_input_and_replay_exactly_once() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    let manifest = serde_json::json!({"version":1,"annotations":[
        {"id":"first","quote":"原文😀","comment":"为什么？","source":{"message":2,"start":0,"end":4}},
        {"id":"second","quote":"缓存","comment":"请比较价格","source":{"message":2,"start":10,"end":12}}
    ]});
    let prompt = format!("annotation-fixture\n\n会话注释（所选原文与用户评论）：\n{manifest}");
    assert!(matches!(
        send(&mut client, &id, "annotated-send", &prompt).await,
        Response::Accepted { duplicate: false }
    ));
    let events = wait(&mut client, &id, Status::Completed).await;
    let reply: String = events
        .iter()
        .filter_map(|e| match &e.event {
            EventKind::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        reply, prompt,
        "native fixture must receive the entire annotation context"
    );
    drop(client);
    let mut reconnected = host.client().await;
    let events = wait(&mut reconnected, &id, Status::Completed).await;
    assert_eq!(events.iter().filter(|e| matches!(&e.event, EventKind::User {text, request_id} if text == &prompt && request_id == "annotated-send")).count(), 1);
    assert!(matches!(
        send(&mut reconnected, &id, "annotated-send", &prompt).await,
        Response::Accepted { duplicate: true }
    ));
    let events = wait(&mut reconnected, &id, Status::Completed).await;
    assert_eq!(events.iter().filter(|e| matches!(&e.event, EventKind::User {request_id, ..} if request_id == "annotated-send")).count(), 1);
    assert!(matches!(
        send(
            &mut reconnected,
            &id,
            "annotated-send",
            &prompt.replace("为什么？", "不同问题")
        )
        .await,
        Response::Error { .. }
    ));
}
#[tokio::test]
async fn denies_permissions_and_bounds_paths_and_failures() {
    let host = Host::start().await;
    let mut c = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut c, project.path()).await;
    send(&mut c, &id, "deny", "approve").await;
    let approval_id = permission(&wait(&mut c, &id, Status::Waiting).await);
    ask(
        &mut c,
        Request::Approve {
            session_id: id.clone(),
            request_id: approval_id.clone(),
            allow: false,
        },
    )
    .await;
    wait(&mut c, &id, Status::Completed).await;
    assert!(!project.path().join("approved.txt").exists());
    let project_id = match ask(&mut c, Request::Projects).await {
        Response::Projects { projects } => projects[0].id.clone(),
        _ => unreachable!(),
    };
    assert!(matches!(
        ask(
            &mut c,
            Request::ReadFile {
                project_id: project_id.clone(),
                path: "../../etc/passwd".into()
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut c,
            Request::CreateSession {
                project_id,
                agent: "unknown".into()
            }
        )
        .await,
        Response::Error { .. }
    ));
    for text in ["malformed", "exit"] {
        assert!(matches!(
            ask(
                &mut c,
                Request::OpenAgentSession {
                    session_id: id.clone(),
                    provider: None
                }
            )
            .await,
            Response::Ok
        ));
        let pid = agent_pid(project.path());
        send(&mut c, &id, text, text).await;
        let events = wait(&mut c, &id, Status::Failed).await;
        assert!(events.iter().any(|e| matches!(
            e.event,
            EventKind::State {
                status: Status::Failed,
                ..
            }
        )));
        assert_gone(pid).await;
        let Response::Session { session } = ask(
            &mut c,
            Request::Session {
                session_id: id.clone(),
            },
        )
        .await
        else {
            panic!("session");
        };
        let close_id = session
            .agent_close_pending
            .expect("native close evidence is missing");
        assert!(matches!(
            ask(
                &mut c,
                Request::ConfirmAgentClosed {
                    session_id: id.clone(),
                    close_id,
                }
            )
            .await,
            Response::Session { session } if session.agent_close_pending.is_none()
        ));
    }
}
#[tokio::test]
async fn concurrent_agents_and_cancellation_are_isolated() {
    let host = Host::start().await;
    let mut c = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let a = session(&mut c, project.path()).await;
    let b = session(&mut c, project.path()).await;
    send(&mut c, &a, "hang", "hang").await;
    send(&mut c, &b, "fast", "hello").await;
    wait(&mut c, &b, Status::Completed).await;
    let deadline = Instant::now() + Duration::from_secs(5);
    let child = loop {
        let events = match ask(
            &mut c,
            Request::Poll {
                session_id: a.clone(),
                after: 0.0,
            },
        )
        .await
        {
            Response::Events { events, .. } => events,
            _ => unreachable!(),
        };
        if let Some(pid) = events.iter().find_map(|e| {
            if let EventKind::Text { text } = &e.event {
                text.strip_prefix("child:")
                    .and_then(|s| s.parse::<i32>().ok())
            } else {
                None
            }
        }) {
            break pid;
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    ask(
        &mut c,
        Request::Cancel {
            session_id: a.clone(),
        },
    )
    .await;
    wait(&mut c, &a, Status::Stopped).await;
    let deadline = Instant::now() + Duration::from_secs(5);
    while kill(Pid::from_raw(child), None).is_ok() {
        assert!(
            Instant::now() < deadline,
            "child escaped process-group cancellation"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn inspection_reads_host_files_and_both_git_views() {
    let host = Host::start().await;
    let mut c = host.client().await;
    let project = tempfile::tempdir().unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(project.path())
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(project.path().join("hello.txt"), "staged\n").unwrap();
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(project.path())
            .args(["add", "hello.txt"])
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(project.path().join("hello.txt"), "working\n").unwrap();
    let id = match ask(
        &mut c,
        Request::AddProject {
            path: project.path().to_string_lossy().into_owned(),
            name: None,
        },
    )
    .await
    {
        Response::Project { project } => project.id,
        r => panic!("{r:?}"),
    };
    assert!(
        matches!(ask(&mut c, Request::ReadFile { project_id: id.clone(), path: "hello.txt".into() }).await, Response::Content { text, truncated: false } if text == "working\n")
    );
    assert!(
        matches!(ask(&mut c, Request::Files { project_id: id.clone(), path: "".into() }).await, Response::Files { entries } if entries.iter().any(|e| e.name == "hello.txt") && entries.iter().all(|e| e.name != ".git"))
    );
    let outside = tempfile::tempdir().unwrap();
    let external = outside.path().join("reference.txt");
    std::fs::write(&external, "external reference").unwrap();
    let absolute = external
        .canonicalize()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        matches!(ask(&mut c, Request::ResolveReference { project_id: id.clone(), path: absolute.clone() }).await,
        Response::FileReference { entry } if entry.path == absolute && !entry.directory)
    );
    assert!(matches!(
        ask(
            &mut c,
            Request::ReadFile {
                project_id: id.clone(),
                path: absolute
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut c,
            Request::ResolveReference {
                project_id: id.clone(),
                path: "../outside".into()
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut c,
            Request::ResolveReference {
                project_id: "unknown".into(),
                path: external.to_str().unwrap().into()
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(
        matches!(ask(&mut c, Request::Diff { project_id: id.clone() }).await, Response::Content { text, .. } if text.contains("+working") && text.contains("+staged"))
    );
    assert!(
        matches!(ask(&mut c, Request::Changes { project_id: id.clone() }).await, Response::Changes { entries, truncated: false } if entries.iter().filter(|entry| entry.path == "hello.txt").count() == 2)
    );
    assert!(
        matches!(ask(&mut c, Request::ChangeDiff { project_id: id.clone(), path: "hello.txt".into(), section: latte_work_protocol::ChangeSection::Staged }).await, Response::Content { text, truncated: false } if text.contains("+staged") && !text.contains("+working"))
    );
    assert!(matches!(
        ask(
            &mut c,
            Request::ChangeDiff {
                project_id: id.clone(),
                path: "../outside".into(),
                section: latte_work_protocol::ChangeSection::Untracked
            }
        )
        .await,
        Response::Error { .. }
    ));
    std::fs::write(project.path().join("binary"), [0, 1, 2]).unwrap();
    assert!(matches!(
        ask(
            &mut c,
            Request::ReadFile {
                project_id: id.clone(),
                path: "binary".into()
            }
        )
        .await,
        Response::Error { .. }
    ));
    std::fs::write(project.path().join("large"), vec![b'a'; 600 * 1024]).unwrap();
    assert!(
        matches!(ask(&mut c, Request::ReadFile { project_id: id, path: "large".into() }).await, Response::Content { text, truncated: true } if text.len() == 512 * 1024)
    );
}

#[tokio::test]
async fn provider_catalog_local_binding_and_remote_sync_use_host_protocol() {
    use latte_work_protocol::{ProviderAuth, ProviderDraft, ProviderProtocol, ProviderTarget};
    use std::os::unix::fs::PermissionsExt;
    let remote = Host::start().await;
    let ssh_dir = tempfile::tempdir().unwrap();
    let ssh = ssh_dir.path().join("ssh");
    let bin = serde_json::to_string(env!("CARGO_BIN_EXE_latte-continue-server")).unwrap();
    let state = serde_json::to_string(&remote.directory.path().to_string_lossy()).unwrap();
    std::fs::write(&ssh,format!("#!/usr/bin/env python3\nimport os,sys\nif 'offline-fixture' in sys.argv: sys.exit(1)\nos.execv({bin},[{bin},'connect','--state-dir',{state}])\n")).unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let directory = private_state_directory("lw-");
    let process = Command::new(env!("CARGO_BIN_EXE_latte-continue-server"))
        .args(["serve", "--state-dir"])
        .arg(directory.path())
        .env(
            "LATTE_WORK_CLAUDE",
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
    let local = Host {
        directory,
        process,
        environment: Vec::new(),
    };
    wait_ready(local.directory.path(), Duration::from_secs(10)).await;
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
        matches!(ask(&mut r, Request::Models { project_id: None, agent: "claude".into(), model: None }).await, Response::Models { models, .. } if models == ["first", "alternate"])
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
async fn rename_and_remove_project_preserve_files_sessions_and_restore_identity() {
    let host = Host::start().await;
    let mut c = host.client().await;
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("keep.txt"), "keep").unwrap();
    let sid = session(&mut c, directory.path()).await;
    let pid = match ask(&mut c, Request::Projects).await {
        Response::Projects { projects } => projects[0].id.clone(),
        _ => unreachable!(),
    };
    assert!(
        matches!(ask(&mut c,Request::RenameProject{project_id:pid.clone(),name:"  Renamed  ".into()}).await,Response::Project{project} if project.name=="Renamed")
    );
    assert!(matches!(
        ask(
            &mut c,
            Request::RenameProject {
                project_id: pid.clone(),
                name: "\n".into()
            }
        )
        .await,
        Response::Error { .. }
    ));
    send(&mut c, &sid, "pending", "hang").await;
    assert!(matches!(
        ask(
            &mut c,
            Request::RemoveProject {
                project_id: pid.clone()
            }
        )
        .await,
        Response::Error { .. }
    ));
    ask(
        &mut c,
        Request::Cancel {
            session_id: sid.clone(),
        },
    )
    .await;
    wait(&mut c, &sid, Status::Stopped).await;
    assert!(
        matches!(ask(&mut c,Request::RemoveProject{project_id:pid.clone()}).await,Response::Projects{projects} if projects.is_empty())
    );
    assert_eq!(
        std::fs::read_to_string(directory.path().join("keep.txt")).unwrap(),
        "keep"
    );
    let mut reconnect = host.client().await;
    assert!(
        matches!(ask(&mut reconnect,Request::Projects).await,Response::Projects{projects} if projects.is_empty())
    );
    assert!(
        matches!(ask(&mut reconnect,Request::AddProject{path:directory.path().to_string_lossy().into_owned(),name:None}).await,Response::Project{project} if project.id==pid&&project.name=="Renamed")
    );
    assert!(
        matches!(ask(&mut reconnect,Request::Sessions{project_id:pid}).await,Response::Sessions{sessions} if sessions.iter().any(|s|s.id==sid))
    );
}

#[tokio::test]
async fn models_select_per_turn_validate_and_persist_without_changing_provider() {
    use latte_work_protocol::{ProviderAuth, ProviderDraft, ProviderProtocol};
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
        matches!(ask(&mut c, Request::Models { project_id: None, agent: "claude".into(), model: None }).await, Response::Models { default_model: Some(model), models, .. } if model == "first" && models == ["first", "second", "third"])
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
async fn automatic_native_title_is_persisted_once_without_an_extra_turn() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    assert!(matches!(
        send(&mut client, &id, "auto-title", "native-auto-title").await,
        Response::Accepted { duplicate: false }
    ));
    wait(&mut client, &id, Status::Completed).await;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if matches!(ask(&mut client, Request::Session { session_id:id.clone() }).await, Response::Session { session } if session.title=="Friendly generated title" && !session.custom_title && session.status==Status::Completed)
        {
            break;
        }
        assert!(Instant::now() < deadline, "generated title did not arrive");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut reconnect = host.client().await;
    assert!(
        matches!(ask(&mut reconnect, Request::Session {session_id:id.clone()}).await, Response::Session {session} if session.title=="Friendly generated title" && !session.custom_title)
    );
    send(&mut reconnect, &id, "auto-title-followup", "followup").await;
    let events = wait(&mut reconnect, &id, Status::Completed).await;
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.event, EventKind::User { .. }))
            .count(),
        2
    );
    let text: String = events
        .iter()
        .filter_map(|e| match &e.event {
            EventKind::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "fresh:你好resumed:你好");
    assert_eq!(
        std::fs::read_to_string(project.path().join("fixture-title-requests")).unwrap(),
        "native-auto-title\n"
    );
}

#[tokio::test]
async fn delayed_automatic_title_preserves_manual_name_and_unsupported_is_nonfatal() {
    for unsupported in [false, true] {
        let host = Host::start().await;
        let mut client = host.client().await;
        let project = tempfile::tempdir().unwrap();
        let id = session(&mut client, project.path()).await;
        let prompt = if unsupported {
            "native-auto-title-unsupported"
        } else {
            "native-auto-title-held"
        };
        send(&mut client, &id, "auto-title", prompt).await;
        wait(&mut client, &id, Status::Completed).await;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !project.path().join("fixture-title-requests").exists() {
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if !unsupported {
            assert!(
                matches!(ask(&mut client, Request::RenameSession { provider: None,session_id:id.clone(),title:"My manual name".into()}).await, Response::Session {session} if session.custom_title)
            );
            std::fs::write(project.path().join("title-release"), "").unwrap();
        }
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
            assert_eq!(session.status, Status::Completed);
            assert_eq!(
                events
                    .iter()
                    .filter(|e| matches!(e.event, EventKind::User { .. }))
                    .count(),
                1
            );
            if unsupported {
                if events.iter().any(|e|matches!(&e.event,EventKind::Notice{text} if text.contains("unsupported generate_session_title"))) {
                    assert!(!session.custom_title);
                    assert_eq!(session.title, prompt);
                    break;
                }
            } else if project.path().join("fixture-title-response").exists() {
                assert_eq!(session.title, "My manual name");
                assert!(session.custom_title);
                break;
            }
            assert!(Instant::now() < deadline, "title metadata did not settle");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        send(&mut client, &id, "title-followup", "followup").await;
        wait(&mut client, &id, Status::Completed).await;
        if !unsupported {
            assert!(
                matches!(ask(&mut client, Request::Session {session_id:id.clone()}).await, Response::Session {session} if session.title=="My manual name" && session.custom_title)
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
            send(&mut client, &id, "manual-title-resume", "native-auto-title").await;
            wait(&mut client, &id, Status::Completed).await;
            assert_eq!(
                std::fs::read_to_string(project.path().join("fixture-title-requests")).unwrap(),
                "native-auto-title-held\n"
            );
        }
    }
}

#[tokio::test]
async fn invalid_successful_native_title_response_keeps_fallback_and_reports_metadata_failure() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    send(&mut client, &id, "empty-title", "native-auto-title-empty").await;
    let deadline = Instant::now() + Duration::from_secs(10);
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
        if events
            .iter()
            .any(|e| matches!(&e.event,EventKind::Notice{text} if text.contains("未返回有效标题")))
        {
            assert_eq!(session.status, Status::Completed);
            assert_eq!(session.title, "native-auto-title-empty");
            assert!(!session.custom_title);
            assert_eq!(
                events
                    .iter()
                    .filter(|e| matches!(e.event, EventKind::User { .. }))
                    .count(),
                1
            );
            break;
        }
        assert!(Instant::now() < deadline, "missing metadata failure notice");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn generated_native_titles_refresh_without_closing_the_agent() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    send(
        &mut client,
        &id,
        "title-generated",
        "native-generated-title",
    )
    .await;
    wait(&mut client, &id, Status::Completed).await;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let response = ask(
            &mut client,
            Request::Session {
                session_id: id.clone(),
            },
        )
        .await;
        if matches!(response, Response::Session { session } if session.title=="Generated native title" && !session.custom_title && session.agent_session_open==Some(true))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "AI native title did not refresh while open"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn native_session_titles_sync_both_ways_without_sending_or_stopping_turns() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    send(&mut client, &id, "title-r1", "native-title").await;
    let events = wait(&mut client, &id, Status::Completed).await;
    let before = events
        .iter()
        .filter(|e| matches!(e.event, EventKind::User { .. }))
        .count();
    assert!(
        matches!(ask(&mut client,Request::Session{session_id:id.clone()}).await,Response::Session{session} if session.title=="Native session name" && session.custom_title)
    );
    let rename = |title: &str| Request::RenameSession {
        provider: None,
        session_id: id.clone(),
        title: title.into(),
    };
    assert!(
        matches!(ask(&mut client,rename("Manual title")).await,Response::Session{session} if session.title=="Manual title" && session.custom_title)
    );
    assert!(matches!(
        ask(&mut client, rename("FAIL_TITLE")).await,
        Response::Error { .. }
    ));
    assert!(
        matches!(ask(&mut client,Request::Poll{session_id:id.clone(),after:0.0}).await,Response::Events{session,events,..} if session.title=="Manual title" && session.status==Status::Completed && events.iter().filter(|e|matches!(e.event,EventKind::User{..})).count()==before)
    );
    send(&mut client, &id, "title-r2", "native-title-update").await;
    wait(&mut client, &id, Status::Completed).await;
    assert!(
        matches!(ask(&mut client,Request::Session{session_id:id.clone()}).await,Response::Session{session} if session.title=="Native renamed session" && session.custom_title)
    );
    // Live rename while work is running must not end the turn or create a prompt.
    send(&mut client, &id, "title-hang", "hang").await;
    assert!(
        matches!(ask(&mut client,rename("While running")).await,Response::Session{session} if session.title=="While running" && session.status==Status::Running)
    );
    ask(
        &mut client,
        Request::Cancel {
            session_id: id.clone(),
        },
    )
    .await;
    wait(&mut client, &id, Status::Stopped).await;
    assert!(matches!(
        ask(
            &mut client,
            Request::CloseAgentSession {
                session_id: id.clone(),
                only_if_idle: None,
            },
        )
        .await,
        Response::Ok
    ));
    assert!(
        matches!(ask(&mut client,rename("Closed title")).await,Response::Session{session} if session.title=="Closed title" && session.agent_session_open==Some(false))
    );
    let cwd = project.path().canonicalize().unwrap();
    let name: String = cwd
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let native = host
        .directory
        .path()
        .join("claude-config/projects")
        .join(name)
        .join("11111111-1111-4111-8111-111111111111.jsonl");
    let saved = std::fs::read_to_string(&native).unwrap();
    assert!(saved.contains("Closed title"));
    assert!(saved.contains("Manual title") && saved.contains("While running"));
    // An external native rename is reflected on read, including across reconnect.
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&native)
        .unwrap();
    writeln!(file,"{}",serde_json::json!({"type":"custom-title","customTitle":"External title","sessionId":"11111111-1111-4111-8111-111111111111"})).unwrap();
    for _ in 0..200 {
        writeln!(
            file,
            "{}",
            serde_json::json!({"type":"assistant","message":{"content":"padding".repeat(100)}})
        )
        .unwrap();
    }
    let mut reconnect = host.client().await;
    // Native file reads are debounced across clients; external renames appear
    // on a later metadata read, without launching an Agent or sending a prompt.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let response = ask(
            &mut reconnect,
            Request::Session {
                session_id: id.clone(),
            },
        )
        .await;
        if matches!(response, Response::Session { session } if session.title=="External title" && session.custom_title)
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "external title was not refreshed"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    ask(
        &mut reconnect,
        Request::OpenAgentSession {
            session_id: id.clone(),
            provider: None,
        },
    )
    .await;
    send(&mut reconnect, &id, "title-r3", "identity").await;
    wait(&mut reconnect, &id, Status::Completed).await;
    assert!(
        matches!(ask(&mut reconnect,Request::Session{session_id:id}).await,Response::Session{session} if session.title=="External title")
    );
}

#[tokio::test]
async fn archive_closes_native_sessions_and_background_processes_before_hiding_the_task() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    send(&mut client, &id, "background", "background").await;
    let saved = wait(&mut client, &id, Status::Completed).await;
    let pid = agent_pid(project.path());
    let child = saved
        .iter()
        .find_map(|entry| match &entry.event {
            EventKind::Text { text } => text
                .strip_prefix("background:")
                .and_then(|s| s.parse::<i32>().ok()),
            _ => None,
        })
        .unwrap();
    assert!(kill(Pid::from_raw(pid), None).is_ok());
    assert!(kill(Pid::from_raw(child), None).is_ok());
    let resource = latte_work_protocol::lifecycle::Resource::AgentSession(id.clone());
    let server_id = client.server_id().to_owned();
    client
        .claim_resources("before-archive".into(), vec![resource.clone()])
        .await
        .unwrap();
    assert!(
        matches!(ask(&mut client, Request::ArchiveSession {session_id:id.clone(),archived:true}).await,
        Response::Session {session} if session.archived && session.status==Status::Completed && session.agent_session_open==Some(false) && session.agent_session_busy==Some(false))
    );
    assert_gone(pid).await;
    assert_gone(child).await;
    let Response::Events { events, .. } = ask(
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
    for previous in &saved {
        assert!(events.iter().any(|entry| entry.seq == previous.seq
            && serde_json::to_value(&entry.event).unwrap()
                == serde_json::to_value(&previous.event).unwrap()));
    }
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
    assert!(matches!(
        ask(
            &mut client,
            Request::ResumeMessageQueue {
                session_id: id.clone(),
                provider: None
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(
        matches!(ask(&mut client, Request::ArchiveSession {session_id:id.clone(),archived:false}).await,
        Response::Session {session} if !session.archived && session.agent_session_open==Some(false))
    );
    assert_eq!(
        agent_pid(project.path()),
        pid,
        "unarchive must not start another CLI"
    );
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
    let reopened_pid = agent_pid(project.path());
    assert!(
        client
            .adopt_resources(
                server_id,
                "before-archive".into(),
                "new-window".into(),
                vec![resource]
            )
            .await
            .unwrap()
            .is_empty(),
        "archive must also release the former owner's resource record"
    );
    assert!(
        matches!(ask(&mut client, Request::ArchiveSession {session_id:id,archived:true}).await,
        Response::Session {session} if session.archived && session.agent_session_open==Some(false))
    );
    assert_gone(reopened_pid).await;
}
#[tokio::test]
async fn archive_serializes_with_concurrent_open_and_refuses_running_tasks() {
    let host = Host::start().await;
    let project = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let mut other = host.client().await;
    let id = session(&mut client, project.path()).await;
    ask(
        &mut client,
        Request::OpenAgentSession {
            session_id: id.clone(),
            provider: None,
        },
    )
    .await;
    let pid = agent_pid(project.path());
    let (archived, opened) = tokio::join!(
        ask(
            &mut client,
            Request::ArchiveSession {
                session_id: id.clone(),
                archived: true
            }
        ),
        ask(
            &mut other,
            Request::OpenAgentSession {
                session_id: id.clone(),
                provider: None
            }
        ),
    );
    assert!(
        matches!(archived, Response::Session {session} if session.archived && session.agent_session_open==Some(false))
    );
    // Opening can win admission before archive, or lose to the archived-state
    // check. An unrelated error must not make this race test pass.
    match opened {
        Response::Ok => {}
        Response::Error { message, .. } => assert!(message.contains("请先取消归档"), "{message}"),
        other => panic!("unexpected concurrent open response: {other:?}"),
    }
    assert_gone(pid).await;
    assert!(
        matches!(ask(&mut other, Request::Session {session_id:id.clone()}).await,
        Response::Session {session} if session.archived && session.agent_session_open==Some(false))
    );
    assert!(
        matches!(ask(&mut other, Request::OpenAgentSession {session_id:id.clone(),provider:None}).await,
        Response::Error {message,..} if message.contains("请先取消归档"))
    );
    ask(
        &mut client,
        Request::ArchiveSession {
            session_id: id.clone(),
            archived: false,
        },
    )
    .await;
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
    send(&mut client, &id, "running", "hang").await;
    wait(&mut client, &id, Status::Running).await;
    let pid = agent_pid(project.path());
    assert!(
        matches!(ask(&mut other, Request::ArchiveSession {session_id:id.clone(),archived:true}).await,
        Response::Error {message,..} if message.contains("先停止"))
    );
    assert!(kill(Pid::from_raw(pid), None).is_ok());
    assert!(
        matches!(ask(&mut client, Request::Session {session_id:id}).await,
        Response::Session {session} if !session.archived && session.status==Status::Running)
    );
}

#[tokio::test]
async fn session_menu_metadata_is_durable_and_host_scoped() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    assert!(
        matches!(ask(&mut client, Request::RenameSession { provider: None, session_id: id.clone(), title: "Renamed".into() }).await,
        Response::Session { session } if session.title == "Renamed" && session.custom_title)
    );
    ask(
        &mut client,
        Request::PinSession {
            session_id: id.clone(),
            pinned: true,
        },
    )
    .await;
    ask(
        &mut client,
        Request::MarkSessionUnread {
            session_id: id.clone(),
            unread: true,
        },
    )
    .await;
    let mut second = host.client().await;
    assert!(matches!(ask(&mut second, Request::PinnedSessions).await,
        Response::Sessions { sessions } if sessions.len() == 1 && sessions[0].id == id && sessions[0].unread));
    let other_host = Host::start().await;
    let mut other = other_host.client().await;
    assert!(
        matches!(ask(&mut other, Request::PinnedSessions).await, Response::Sessions { sessions } if sessions.is_empty())
    );
    assert!(matches!(
        ask(
            &mut other,
            Request::RenameSession {
                provider: None,
                session_id: id.clone(),
                title: "wrong host".into()
            }
        )
        .await,
        Response::Error { .. }
    ));
    ask(
        &mut client,
        Request::ArchiveSession {
            session_id: id.clone(),
            archived: true,
        },
    )
    .await;
    assert!(
        matches!(ask(&mut second, Request::PinnedSessions).await, Response::Sessions { sessions } if sessions.is_empty())
    );
    assert!(
        matches!(ask(&mut second, Request::Poll { session_id: id.clone(), after: 0.0 }).await,
        Response::Events { session, events, .. } if session.archived && session.title == "Renamed" && events.is_empty())
    );
    assert!(
        matches!(ask(&mut client, Request::ArchiveSession { session_id: id, archived: false }).await,
        Response::Session { session } if !session.archived && session.pinned_at.is_none())
    );
}

#[tokio::test]
async fn effort_is_applied_on_launch_resume_and_reset() {
    use latte_work_protocol::Effort;
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    assert!(
        matches!(ask(&mut client, Request::Models { project_id: None, agent: "claude".into(), model: Some("haiku".into()) }).await,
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
    use latte_work_protocol::{ProviderAuth, ProviderDraft, ProviderProtocol};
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
    use latte_work_protocol::{ProviderSnapshot, TurnProvider};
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
    use latte_work_client::request_with_provider;
    use latte_work_protocol::{ProviderAuth, ProviderDraft, ProviderProtocol, TurnProvider};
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

async fn terminal_project(client: &mut Client, path: &Path) -> String {
    match ask(
        client,
        Request::AddProject {
            path: path.to_string_lossy().into_owned(),
            name: None,
        },
    )
    .await
    {
        Response::Project { project } => project.id,
        r => panic!("{r:?}"),
    }
}
async fn terminal_write(client: &mut Client, id: &str, data: &[u8]) {
    let response = ask(
        client,
        Request::WriteTerminal {
            terminal_id: id.into(),
            data: data.to_vec(),
            only_if_idle: None,
        },
    )
    .await;
    assert!(
        matches!(response, Response::Ok),
        "WriteTerminal ({} bytes): {response:?}",
        data.len()
    );
}
async fn terminal_until(client: &mut Client, id: &str, cursor: &mut f64, needle: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut bytes = Vec::new();
    loop {
        match ask(
            client,
            Request::ReadTerminal {
                terminal_id: id.into(),
                after: *cursor,
            },
        )
        .await
        {
            Response::TerminalOutput {
                data,
                next,
                truncated,
                ..
            } => {
                assert!(!truncated);
                *cursor = next;
                bytes.extend(data);
                let output = String::from_utf8_lossy(&bytes);
                if output.contains(needle) {
                    return output.into_owned();
                }
            }
            r => panic!("{r:?}"),
        }
        assert!(
            Instant::now() < deadline,
            "missing {needle:?}, output: {:?}",
            String::from_utf8_lossy(&bytes)
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}
#[tokio::test]
async fn terminal_drains_output_while_a_large_input_waits_for_the_slave() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let project_id = terminal_project(&mut client, project.path()).await;
    let id = uuid::Uuid::new_v4().to_string();
    let script = project.path().join("duplex.py");
    std::fs::write(
        &script,
        r#"import os, signal, sys, termios, tty
signal.alarm(10)
original = termios.tcgetattr(0)
try:
    tty.setraw(0)
    os.write(1, b'RAW_READY\n')
    assert os.read(0, 1) == b'G'
    sys.stdout.buffer.write(b'v' * (4 * 1024 * 1024))
    sys.stdout.buffer.flush()
    remaining = 16383
    while remaining:
        data = os.read(0, remaining)
        assert data
        remaining -= len(data)
    os.write(1, b'\r\nDUPLEX_OK\r\n')
finally:
    termios.tcsetattr(0, termios.TCSANOW, original)
"#,
    )
    .unwrap();
    assert!(matches!(
        ask(
            &mut client,
            Request::CreateTerminal {
                repo_path: None,
                session_id: None,
                project_id,
                terminal_id: id.clone(),
                cols: 80,
                rows: 24,
                cwd: None,
            }
        )
        .await,
        Response::Terminal { .. }
    ));
    terminal_write(
        &mut client,
        &id,
        format!("python3 '{}'\n", script.display()).as_bytes(),
    )
    .await;
    let mut cursor = 0.0;
    terminal_until(&mut client, &id, &mut cursor, "RAW_READY").await;
    let mut input = vec![b'x'; 16 * 1024];
    input[0] = b'G';
    terminal_write(&mut client, &id, &input).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut tail = Vec::new();
    loop {
        let Response::TerminalOutput { data, next, .. } = ask(
            &mut client,
            Request::ReadTerminal {
                terminal_id: id.clone(),
                after: cursor,
            },
        )
        .await
        else {
            panic!("terminal output failed")
        };
        assert!(next >= cursor);
        cursor = next;
        tail.extend(data);
        if tail
            .windows(b"DUPLEX_OK".len())
            .any(|part| part == b"DUPLEX_OK")
        {
            break;
        }
        tail.drain(..tail.len().saturating_sub(128));
        assert!(Instant::now() < deadline, "duplex transfer stalled");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(matches!(
        ask(&mut client, Request::CloseTerminal { terminal_id: id }).await,
        Response::Ok
    ));
}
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
fn process_is_running(pid: Pid) -> bool {
    if kill(pid, None).is_err() {
        return false;
    }
    // kill(pid, 0) also succeeds for a terminated process awaiting reaping.
    // In particular, macOS runners can retain an orphaned zombie temporarily.
    let result = Command::new("/bin/ps")
        .args(["-p", &pid.as_raw().to_string(), "-o", "stat="])
        .output()
        .unwrap();
    let state = String::from_utf8(result.stdout).unwrap();
    if state.trim().is_empty() {
        assert_eq!(result.status.code(), Some(1), "process query failed");
        return false;
    }
    assert!(result.status.success(), "process query failed");
    !state.trim_start().starts_with('Z')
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
        .env("LATTE_WORK_AGENT_ENV", "inherit")
        .arg("serve")
        .arg("--state-dir")
        .arg(host.directory.path())
        .env("LATTE_WORK_CLAUDE", "/missing-test-claude")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_ready(host.directory.path(), Duration::from_secs(5)).await;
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
async fn completed_turn_is_unread_until_acknowledged_across_clients() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    send(&mut client, &id, "unread-turn", "hello").await;
    wait(&mut client, &id, Status::Completed).await;
    drop(client);
    let mut client = host.client().await;
    assert!(matches!(
        ask(&mut client, Request::Poll { session_id: id.clone(), after: 0.0 }).await,
        Response::Events { session, .. } if session.unread && session.status == Status::Completed
    ));
    assert!(matches!(
        ask(&mut client, Request::MarkSessionUnread { session_id: id.clone(), unread: false }).await,
        Response::Session { session } if !session.unread
    ));
    let mut other = host.client().await;
    assert!(matches!(
        ask(&mut other, Request::Poll { session_id: id, after: 0.0 }).await,
        Response::Events { session, .. } if !session.unread
    ));
}

async fn lifecycle(path: &Path, request: serde_json::Value) -> serde_json::Value {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut stream = Endpoint::open(path)
            .unwrap()
            .connect(Duration::from_secs(3))
            .await
            .unwrap();
        stream
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).unwrap()
    })
    .await
    .unwrap()
}

async fn upgrade_poll_all(
    client: &mut Client,
    id: &str,
) -> (Status, Vec<latte_work_protocol::Event>) {
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut after = 0.0;
        let mut all = Vec::new();
        for _ in 0..100 {
            let Response::Events {
                session,
                events,
                has_more,
                ..
            } = ask(
                client,
                Request::Poll {
                    session_id: id.into(),
                    after,
                },
            )
            .await
            else {
                panic!("upgrade reconciliation must return events")
            };
            for event in &events {
                assert!(event.seq > after, "Poll cursor did not advance");
                after = event.seq;
            }
            assert!(
                !has_more || !events.is_empty(),
                "empty unfinished Poll page"
            );
            all.extend(events);
            if !has_more {
                return (session.status, all);
            }
        }
        panic!("upgrade reconciliation exceeded 100 Poll pages")
    })
    .await
    .expect("upgrade reconciliation Poll timeout")
}

fn upgrade_execution_files(host: &Host, project: &Path) -> Vec<Option<Vec<u8>>> {
    use std::io::Read;
    const MAX_EVIDENCE_BYTES: u64 = 1024 * 1024;
    let name: String = project
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    [
        project.join("fixture-agent-pid"),
        project.join("approved.txt"),
        host.directory
            .path()
            .join("claude-config/projects")
            .join(name)
            .join("11111111-1111-4111-8111-111111111111.jsonl"),
    ]
    .iter()
    .map(|path| match std::fs::File::open(path) {
        Ok(file) => {
            let metadata = file.metadata().unwrap();
            assert!(
                metadata.len() <= MAX_EVIDENCE_BYTES,
                "fixture evidence too large"
            );
            let mut bytes = Vec::new();
            file.take(MAX_EVIDENCE_BYTES + 1)
                .read_to_end(&mut bytes)
                .unwrap();
            assert!(
                bytes.len() as u64 <= MAX_EVIDENCE_BYTES,
                "fixture evidence too large"
            );
            Some(bytes)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => panic!("fixture evidence {}: {error}", path.display()),
    })
    .collect()
}

fn assert_upgrade_closed_transport(client: &Client, error: &anyhow::Error) {
    let eof = error.to_string() == "Host 连接已关闭"
        && error.root_cause().to_string() == "Host 连接已关闭";
    let invalidated = error.to_string() == "连接已失效，请重新连接；任务不会自动重发";
    let broken_pipe = error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::BrokenPipe)
    });
    assert!(
        eof || invalidated || broken_pipe,
        "unexpected Send error: {error:#}"
    );
    assert!(client.is_broken(), "closed transport must be invalidated");
}

async fn reconcile_unadmitted_upgrade_send(
    host: &mut Host,
    id: &str,
    old_server_id: &str,
    request_id: &str,
    baseline: &(Status, Vec<latte_work_protocol::Event>),
) {
    host.restart_after_upgrade().await;
    let mut client = host.client().await;
    assert!(matches!(
        ask(&mut client, Request::Hello { version: VERSION }).await,
        Response::Hello { version: VERSION, server_id, .. } if server_id != old_server_id
    ));
    // Reconcile only through reads. Never replay Send or open an agent to resolve EOF.
    let (status, events) = upgrade_poll_all(&mut client, id).await;
    assert_eq!(status, baseline.0);
    assert_ne!(status, Status::Unknown);
    assert!(!events.iter().any(|event| matches!(
        &event.event,
        EventKind::User { request_id: recorded, .. } if recorded == request_id
    )));
    // Exact history equality also rules out new approval, tool and output events.
    assert_eq!(
        serde_json::to_value(events).unwrap(),
        serde_json::to_value(&baseline.1).unwrap()
    );
}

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
    let baseline = upgrade_poll_all(&mut client, &id).await;
    assert_eq!(baseline.0, Status::Stopped);
    let files = upgrade_execution_files(&host, project.path());
    let prepared = lifecycle(dir, prepare).await;
    assert_eq!(prepared["kind"], "upgrade_ready", "{prepared}");
    let sent = client
        .request(Request::Send {
            permission_mode: None,
            provider: None,
            session_id: id.clone(),
            request_id: "must-not-start".into(),
            text: "hello".into(),
            model: None,
            effort: None,
        })
        .await;
    match sent {
        Ok(Response::Error { code, .. }) => assert_eq!(code, "server_upgrading"),
        Err(error) => assert_upgrade_closed_transport(&client, &error),
        other => panic!("post-upgrade Send: {other:?}"),
    }
    reconcile_unadmitted_upgrade_send(
        &mut host,
        &id,
        status["server_id"].as_str().unwrap(),
        "must-not-start",
        &baseline,
    )
    .await;
    assert_eq!(upgrade_execution_files(&host, project.path()), files);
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
    let directory = private_state_directory("lw-upgrade-");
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
    let endpoint = Endpoint::open(&dir).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match endpoint.try_lock_server() {
            Ok(guard) => {
                drop(guard);
                break;
            }
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(error) => panic!("server lock failed: {error}"),
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(hello_a["kind"], "hello", "{hello_a}");
    assert_eq!(hello_a["server_id"], hello_b["server_id"]);
    assert_eq!(hello_a["version"], 1);
    let agents = hello_a["agents"].as_array().unwrap();
    assert_eq!(agents.len(), 5);
    assert!(agents.iter().all(|agent| agent["available"] == true));
    assert_ne!(status["build_id"], "old-build");
}

#[tokio::test]
async fn upgrade_legacy_daemon_returns_actionable_error_without_stopping_it() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let directory = private_state_directory("lw-legacy-");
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
    assert!(
        Endpoint::open(directory.path())
            .unwrap()
            .connect(Duration::from_secs(1))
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
        let directory = private_state_directory("lw-defer-");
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
    use latte_work_protocol::lifecycle::Resource;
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
    use latte_work_protocol::lifecycle::Resource;
    let current = Path::new(env!("CARGO_BIN_EXE_latte-continue-server"));
    let baseline = std::env::var_os("LATTE_WORK_TEST_LEGACY_SERVER").map(PathBuf::from);
    let binary = baseline.as_deref().unwrap_or(current);
    let directory = private_state_directory("lw-");
    let process = Host::spawn_binary(binary, directory.path(), &[], &[]);
    let host = Host {
        directory,
        process,
        environment: Vec::new(),
    };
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
            latte_work_client::CloseReceipt::Closed(closed) => {
                remaining.retain(|r| !closed.contains(r))
            }
            latte_work_client::CloseReceipt::Blocked(resource, reason) => {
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
    use latte_work_protocol::lifecycle::Resource;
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

    let resource = latte_work_protocol::lifecycle::Resource::AgentSession(id.clone());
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
                provider: Some(latte_work_protocol::TurnProvider::Cli),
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
            latte_work_protocol::SubagentStatus::Running
        } else {
            latte_work_protocol::SubagentStatus::Completed
        };
        let ts = if is_running { 0.5 } else { (n + 1) as f64 };
        db.execute(
            "INSERT INTO subagents(session_id,id,native_id,tool_use_id,active,at,data) VALUES (?1,?2,?2,NULL,?3,?4,?5)",
            rusqlite::params![
                &id,
                format!("wire-sub-{n}"),
                i32::from(is_running),
                ts,
                serde_json::to_string(&latte_work_protocol::Subagent {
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
    assert_eq!(p1[0].status, latte_work_protocol::SubagentStatus::Running);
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
async fn native_skill_load_notice_survives_reconnect_without_exposing_context() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let folder = tempfile::tempdir().unwrap();
    let id = session(&mut client, folder.path()).await;
    for (request, mode) in [
        ("first-skill", "native-catalog"),
        ("second-skill", "synthetic-context"),
    ] {
        send(
            &mut client,
            &id,
            request,
            &format!("/project:check skill-load {mode}"),
        )
        .await;
        let events = wait(&mut client, &id, Status::Completed).await;
        let count = events.iter().filter(|event| matches!(&event.event, EventKind::Notice { text } if text == "已加载 Skill：project:check")).count();
        assert_eq!(count, if request == "first-skill" { 1 } else { 2 });
        assert!(
            !serde_json::to_string(&events)
                .unwrap()
                .contains("PRIVATE_SKILL_BODY")
        );
        assert!(
            !events.iter().any(
                |event| matches!(&event.event, EventKind::Tool { name, .. } if name == "Skill")
            )
        );
    }
    drop(client);
    let mut client = host.client().await;
    let Response::Events { events, .. } = ask(
        &mut client,
        Request::Poll {
            session_id: id,
            after: 0.0,
        },
    )
    .await
    else {
        panic!("events response");
    };
    assert_eq!(events.iter().filter(|event| matches!(&event.event, EventKind::Notice { text } if text == "已加载 Skill：project:check")).count(), 2);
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
async fn app_server_commands_and_skills_discover_and_execute_natively_for_codex_and_traex() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let folder = tempfile::tempdir().unwrap();
    let codex_skill = folder.path().join(".codex/skills/repo-codex-skill");
    let traex_skill = folder.path().join(".agents/skills/shared-agent-skill");
    std::fs::create_dir_all(&codex_skill).unwrap();
    std::fs::create_dir_all(&traex_skill).unwrap();
    std::fs::write(
        codex_skill.join("SKILL.md"),
        "---\nname: repo-codex-skill\ndescription: 仓库级 Codex 技能说明\n---\n步骤\n",
    )
    .unwrap();
    std::fs::write(
        traex_skill.join("SKILL.md"),
        "---\nname: shared-agent-skill\ndescription: 共享技能说明\n---\n步骤\n",
    )
    .unwrap();
    let project_id = terminal_project(&mut client, folder.path()).await;

    for (agent, builtin_skill, builtin_label, repo_slug) in [
        (
            "codex",
            "fixture-codex-skill",
            "Codex 技能",
            "repo-codex-skill",
        ),
        (
            "traex",
            "fixture-traex-skill",
            "Traex 技能",
            "shared-agent-skill",
        ),
    ] {
        let response = ask(
            &mut client,
            Request::AgentCommands {
                agent: agent.into(),
                project_id: project_id.clone(),
                provider: Some(latte_work_protocol::TurnProvider::Cli),
            },
        )
        .await;
        match response {
            Response::AgentCommands { commands } => {
                assert!(commands.iter().any(|c| {
                    c.name == "compact"
                        && c.kind == Some(latte_work_protocol::AgentCommandKind::Command)
                }));
                assert!(commands.iter().any(|c| {
                    c.name == "review"
                        && c.kind == Some(latte_work_protocol::AgentCommandKind::Command)
                }));
                assert!(commands.iter().any(|c| {
                    c.name == builtin_skill
                        && c.display_name.as_deref() == Some(builtin_label)
                        && c.kind == Some(latte_work_protocol::AgentCommandKind::Skill)
                }));
                assert!(commands.iter().any(|c| {
                    c.name == repo_slug
                        && c.kind == Some(latte_work_protocol::AgentCommandKind::Skill)
                }));
                assert!(!commands.iter().any(|c| c.name.starts_with("disabled-")));
            }
            other => panic!("unexpected {agent} commands: {other:?}"),
        }
    }
    assert!(!folder.path().join("codex-inputs").exists());
    assert!(!folder.path().join("traex-inputs").exists());

    for (agent, skill_slug, expected_skill_title, builtin_skill, prefix, review_prefix) in [
        (
            "codex",
            "repo-codex-skill",
            "repo-codex-skill",
            "fixture-codex-skill",
            "CODEX:SKILL:fixture-codex-skill:$fixture-codex-skill 检查 @README.md",
            "CODEX_REVIEW:",
        ),
        (
            "traex",
            "shared-agent-skill",
            "shared-agent-skill",
            "fixture-traex-skill",
            "TRAE:SKILL:fixture-traex-skill:$fixture-traex-skill 检查 @README.md",
            "TRAE_REVIEW:",
        ),
    ] {
        let Response::Session { session } = ask(
            &mut client,
            Request::CreateSession {
                project_id: project_id.clone(),
                agent: agent.into(),
            },
        )
        .await
        else {
            panic!("create {agent} session");
        };
        let id = session.id;
        assert!(matches!(
            ask(
                &mut client,
                Request::SkillInfo {
                    provider: None,
                    session_id: id.clone(),
                    name: skill_slug.into(),
                }
            )
            .await,
            Response::SkillInfo { skill: Some(info) } if info.name == expected_skill_title
        ));

        let dispatch = |req_id: &str, text: &str| Request::Send {
            session_id: id.clone(),
            request_id: format!("{agent}-{req_id}"),
            text: text.into(),
            model: None,
            effort: None,
            permission_mode: None,
            provider: Some(latte_work_protocol::TurnProvider::Cli),
        };

        let res = ask(
            &mut client,
            dispatch("run-skill", &format!("/{builtin_skill} 检查 @README.md")),
        )
        .await;
        assert!(
            matches!(res, Response::Accepted { duplicate: false }),
            "{agent} run-skill: {res:?}"
        );
        let events = wait(&mut client, &id, Status::Completed).await;
        assert!(events.iter().any(|e| matches!(
            &e.event,
            EventKind::Notice { text } if text == &format!("已加载 Skill：{builtin_skill}")
        )));
        assert!(
            events
                .iter()
                .any(|e| matches!(&e.event, EventKind::Text { text } if text == prefix))
        );

        assert!(matches!(
            ask(&mut client, dispatch("run-compact", "/compact")).await,
            Response::Accepted { duplicate: false }
        ));
        let events = wait(&mut client, &id, Status::Completed).await;
        assert!(events.iter().any(|e| matches!(
            &e.event,
            EventKind::Notice { text } if text == "已压缩会话上下文。"
        )));

        assert!(matches!(
            ask(
                &mut client,
                dispatch("run-review", "/review 重点检查错误处理")
            )
            .await,
            Response::Accepted { duplicate: false }
        ));
        let events = wait(&mut client, &id, Status::Completed).await;
        assert!(events.iter().any(|e| matches!(
            &e.event,
            EventKind::Text { text }
                if text.starts_with(review_prefix) && text.contains("重点检查错误处理")
        )));

        assert!(matches!(
            ask(&mut client, dispatch("run-unsupported", "/not-a-command")).await,
            Response::Accepted { duplicate: false }
        ));
        let events = wait(&mut client, &id, Status::Failed).await;
        assert!(events.iter().any(|e| matches!(
            &e.event,
            EventKind::State { status: Status::Failed, message: Some(msg) }
                if msg.contains("不支持命令 /not-a-command")
        )));
    }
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
    let provider = latte_work_protocol::TurnProvider::Configured {
        provider: None,
        environment: latte_work_protocol::AgentEnvironment(std::collections::BTreeMap::from([(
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
    async fn completed_history(client: &mut Client, id: &str) -> Vec<latte_work_protocol::Event> {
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
            .find(|t| t.status == latte_work_protocol::SubagentStatus::Completed)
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

#[tokio::test]
async fn pasted_attachments_are_chunked_host_owned_and_abortable() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let id = match ask(
        &mut client,
        Request::BeginAttachment {
            name: "image.png".into(),
            size: 70000,
        },
    )
    .await
    {
        Response::AttachmentUpload { id } => id,
        other => panic!("{other:?}"),
    };
    assert!(matches!(
        ask(
            &mut client,
            Request::AttachmentChunk {
                id: id.clone(),
                offset: 1,
                data: vec![1]
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(&mut client, Request::FinishAttachment { id: id.clone() }).await,
        Response::Error { .. }
    ));
    for (offset, data) in [(0, vec![42; 65536]), (65536, vec![42; 4464])] {
        assert!(matches!(
            ask(
                &mut client,
                Request::AttachmentChunk {
                    id: id.clone(),
                    offset,
                    data
                }
            )
            .await,
            Response::Ok
        ));
    }
    let entry = match ask(&mut client, Request::FinishAttachment { id }).await {
        Response::FileReference { entry } => entry,
        other => panic!("{other:?}"),
    };
    assert!(
        Path::new(&entry.path).starts_with(
            host.directory
                .path()
                .canonicalize()
                .unwrap()
                .join("paste-tmp")
        )
    );
    assert_eq!(std::fs::read(&entry.path).unwrap(), vec![42; 70000]);
    let second = Host::start().await;
    let mut remote = second.client().await;
    let id = match ask(
        &mut remote,
        Request::BeginAttachment {
            name: "remote.txt".into(),
            size: 0,
        },
    )
    .await
    {
        Response::AttachmentUpload { id } => id,
        other => panic!("{other:?}"),
    };
    assert!(matches!(
        ask(&mut client, Request::FinishAttachment { id: id.clone() }).await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(&mut remote, Request::AbortAttachment { id: id.clone() }).await,
        Response::Ok
    ));
    assert!(matches!(
        ask(&mut remote, Request::FinishAttachment { id }).await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut client,
            Request::BeginAttachment {
                name: "../escape".into(),
                size: 0
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut client,
            Request::BeginAttachment {
                name: "huge".into(),
                size: 64 * 1024 * 1024 + 1
            }
        )
        .await,
        Response::Error { .. }
    ));
}

/// The App owns the catalog. No local Server/client is constructed in this flow.
#[tokio::test]
async fn app_providers_and_native_defaults_only_contact_the_selected_host() {
    use latte_work_client::request_with_app_provider;
    use latte_work_config::ProviderStore;
    use latte_work_protocol::{ProviderAuth, ProviderDraft, ProviderProtocol};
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

async fn assert_usage_replayed_after_title_notice(
    host: &Host,
    project: &Path,
    id: &str,
    events: &[latte_work_protocol::Event],
) {
    // Release the title response only after the completed-turn snapshot, so the
    // replay always contains late metadata rather than relying on scheduler timing.
    std::fs::write(project.join("title-release"), "release").unwrap();
    let mut reconnected = host.client().await;
    let deadline = Instant::now() + Duration::from_secs(5);
    let replay = loop {
        let replay = wait(&mut reconnected, id, Status::Completed).await;
        if replay.iter().any(|e| matches!(&e.event, EventKind::Notice { text } if text.contains("自动命名未返回有效标题"))) {
            break replay;
        }
        assert!(Instant::now() < deadline, "late title notice timeout");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(replay.len(), events.len() + 1, "one late title notice");
    assert_eq!(
        serde_json::to_value(events).unwrap(),
        serde_json::to_value(&replay[..events.len()]).unwrap()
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
            phase: latte_work_protocol::ExecutionPhase::Thinking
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
                provider: Some(latte_work_protocol::TurnProvider::Snapshot(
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

pub(crate) fn isolated_python_bin(root: &Path) -> PathBuf {
    let dir = root.join("python-bin");
    std::fs::create_dir_all(&dir).unwrap();
    if let Some(paths) = std::env::var_os("PATH") {
        for entry in std::env::split_paths(&paths) {
            let candidate = entry.join("python3");
            if candidate.is_file() && candidate != Path::new("/usr/bin/python3") {
                let _ = std::os::unix::fs::symlink(&candidate, dir.join("python3"));
                break;
            }
        }
    }
    dir
}

#[tokio::test]
async fn agents_inherit_shell_exports_with_a_minimal_daemon_path() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let python_root = tempfile::tempdir().unwrap();
    let python_bin = isolated_python_bin(python_root.path());
    let daemon_path = std::env::join_paths([
        python_bin.as_path(),
        Path::new("/usr/bin"),
        Path::new("/bin"),
    ])
    .unwrap();
    let shell_path = std::env::join_paths([
        dir.path(),
        python_bin.as_path(),
        Path::new("/usr/bin"),
        Path::new("/bin"),
    ])
    .unwrap();
    let shell = dir.path().join("bash");
    let tool = dir.path().join("latte-env-fixture");
    std::fs::write(
        &tool,
        r#"#!/bin/sh
printf '%s' "$LATTE_TEST_VALUE"
"#,
    )
    .unwrap();
    std::fs::write(
        &shell,
        format!(
            "#!/bin/sh\nexport PATH='{}'\nexport LATTE_TEST_VALUE='shell-loaded'\necho startup-banner\nwhile [ \"$#\" -gt 1 ]; do shift; done\nexec /bin/sh -c \"$1\"\n",
            shell_path.to_str().unwrap()
        ),
    )
    .unwrap();
    for path in [&shell, &tool] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let host = Host::start_with_environment(&[
        ("SHELL", shell.as_os_str()),
        ("PATH", daemon_path.as_os_str()),
        ("LATTE_WORK_AGENT_ENV", std::ffi::OsStr::new("shell")),
    ])
    .await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    assert!(matches!(
        send(&mut client, &id, "env-request", "environment").await,
        Response::Accepted { .. }
    ));
    let events = wait(&mut client, &id, Status::Completed).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.event, EventKind::Text {text} if text == "shell-loaded"))
    );
}

fn agent_pid(project: &Path) -> i32 {
    std::fs::read_to_string(project.join("fixture-agent-pid"))
        .unwrap()
        .parse()
        .unwrap()
}
async fn assert_gone(pid: i32) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while kill(Pid::from_raw(pid), None).is_ok() {
        assert!(
            Instant::now() < deadline,
            "owned process {pid} survived close"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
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
    let host = Host::start_with_environment(&[("LATTE_WORK_CLAUDE", fixture.as_os_str())]).await;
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
    use latte_work_protocol::{Provider, ProviderSnapshot, TurnProvider};
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    assert!(matches!(
        ask(
            &mut client,
            Request::Send {
                provider: Some(latte_work_protocol::TurnProvider::Cli),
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
async fn disconnected_app_quit_preserves_remote_execution_and_reattaches_without_replay() {
    use latte_work_protocol::lifecycle::Resource;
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
        latte_work_protocol::Event {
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
        latte_work_protocol::Event {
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
    use latte_work_protocol::SubagentStatus;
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
async fn task_baselines_and_sources_integrate_with_real_process_reconnect_and_bounded_preview() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let root = project.path().canonicalize().unwrap();
    assert!(
        Command::new("git")
            .current_dir(&root)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(root.join("task.txt"), "initial\n").unwrap();
    assert!(
        Command::new("git")
            .current_dir(&root)
            .args(["add", "."])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .current_dir(&root)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.test",
                "commit",
                "-qm",
                "initial"
            ])
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(root.join("task.txt"), "existing dirty\n").unwrap();
    std::fs::write(root.join("fixture-agent-pid"), "already present\n").unwrap();
    let id = session(&mut client, &root).await;
    let Response::Session { session: task } = ask(
        &mut client,
        Request::Session {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!()
    };
    let external = tempfile::tempdir().unwrap();
    let file = external.path().canonicalize().unwrap().join("image.png");
    std::fs::write(&file, b"\x89PNG\r\n\x1a\n").unwrap();
    let preview = |path: String, offset| Request::PreviewSource {
        project_id: task.project_id.clone(),
        session_id: Some(id.clone()),
        path,
        offset,
    };
    assert!(matches!(
        ask(&mut client, preview(file.to_string_lossy().into(), 0)).await,
        Response::Error { .. }
    ));
    let marker = "\n文件引用（相对路径基于当前项目根目录；绝对路径位于当前执行主机。仅引用路径，按当前权限读取）：\n";
    let text = format!(
        "task-edit{marker}{}",
        serde_json::json!([{"type":"file","path":file,"name":"image.png","mime_type":"image/png"}])
    );
    send(&mut client, &id, "task-r1", &text).await;
    wait(&mut client, &id, Status::Completed).await;
    let summary_request = || Request::ChangeSummary {
        path: None,
        offset: None,
        project_id: task.project_id.clone(),
        session_id: Some(id.clone()),
        ack_rev: None,
    };
    let Response::ChangeSummary { summary } = ask(&mut client, summary_request()).await else {
        panic!()
    };
    let change = summary
        .entries
        .iter()
        .find(|c| c.path == "task.txt")
        .unwrap();
    assert_eq!((change.added, change.removed), (Some(2), Some(1)));
    let baseline_at = summary.baseline_at;
    let Response::Content { text: patch, .. } = ask(
        &mut client,
        Request::TaskChangeDiff {
            session_id: id.clone(),
            path: "task.txt".into(),
        },
    )
    .await
    else {
        panic!()
    };
    assert!(patch.contains("-existing dirty") && patch.contains("+agent change"));
    let mut reconnect = host.client().await;
    let Response::Sources { entries, truncated } = ask(
        &mut reconnect,
        Request::Sources {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!()
    };
    assert!(!truncated);
    let connector = entries
        .iter()
        .find(|s| s.id == "connector:fixture_docs")
        .unwrap();
    assert_eq!(connector.uses, 2);
    assert_eq!(connector.tools.len(), 2);
    assert!(entries.iter().any(|s| s.name == "image.png"));
    let Response::Sources { entries: again, .. } = ask(
        &mut reconnect,
        Request::Sources {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!()
    };
    assert_eq!(again.iter().find(|s| s.id == connector.id).unwrap().uses, 2);
    assert!(
        matches!(ask(&mut reconnect, preview(file.to_string_lossy().into(), 0)).await, Response::SourcePreview { mime_type, data, has_more: false, .. } if mime_type=="image/png" && data.len()==8)
    );
    assert!(matches!(
        ask(&mut reconnect, preview(file.to_string_lossy().into(), 100)).await,
        Response::Error { .. }
    ));
    let other = external.path().join("secret.txt");
    std::fs::write(&other, "private").unwrap();
    std::os::unix::fs::symlink(&other, root.join("escape")).unwrap();
    assert!(matches!(
        ask(&mut reconnect, preview("escape".into(), 0)).await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(&mut reconnect, preview(other.to_string_lossy().into(), 0)).await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut reconnect,
            Request::ResolveReference {
                project_id: task.project_id.clone(),
                path: other.to_string_lossy().into()
            }
        )
        .await,
        Response::FileReference { .. }
    ));
    assert!(matches!(
        ask(&mut reconnect, preview(other.to_string_lossy().into(), 0)).await,
        Response::SourcePreview { .. }
    ));
    assert!(matches!(
        ask(
            &mut reconnect,
            Request::ReadFile {
                project_id: task.project_id.clone(),
                path: other.to_string_lossy().into()
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(matches!(
        send(&mut reconnect, &id, "task-r1", &text).await,
        Response::Accepted { duplicate: true }
    ));
    let Response::ChangeSummary { summary: later } = ask(&mut reconnect, summary_request()).await
    else {
        panic!()
    };
    assert_eq!(later.baseline_at, baseline_at);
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
        assert!(serde_json::to_vec(&response).unwrap().len() < latte_work_protocol::MAX_FRAME);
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
async fn image_outputs_and_frozen_previews_survive_bridge_reconnect_without_live_fallback() {
    use latte_work_protocol::ChangePreviewTarget;
    let host = Host::start().await;
    let mut client = host.client().await;
    assert!(matches!(
        ask(&mut client, Request::Hello { version: VERSION }).await,
        Response::Hello {
            change_preview: true,
            ..
        }
    ));
    let root = tempfile::tempdir().unwrap();
    let old = b"\x89PNG\r\n\x1a\nold\0";
    std::fs::write(root.path().join("fixture.png"), old).unwrap();
    let id = session(&mut client, root.path()).await;
    send(&mut client, &id, "image-r1", "image-output").await;
    let events = wait(&mut client, &id, Status::Completed).await;
    assert!(events.iter().any(|e|matches!(&e.event,EventKind::ToolResult{content,..} if content[1]["mime_type"]=="image/png" && content[1]["data_base64"].is_string() && content[1].get("source").is_none())));
    std::fs::write(root.path().join("fixture.png"), "later live change").unwrap();
    client = host.client().await;
    for (before, expected) in [
        (true, old.as_slice()),
        (false, b"\x89PNG\r\n\x1a\nfixture\0".as_slice()),
    ] {
        let response = ask(
            &mut client,
            Request::PreviewChange {
                target: ChangePreviewTarget::Turn {
                    session_id: id.clone(),
                    request_id: "image-r1".into(),
                },
                path: "fixture.png".into(),
                before,
                offset: 0,
            },
        )
        .await;
        let Response::ChangePreview { chunk: Some(chunk) } = response else {
            panic!("{response:?}")
        };
        assert_eq!(chunk.data, expected);
        assert_eq!(chunk.mime_type, "image/png");
        assert!(!chunk.has_more);
        assert!(chunk.sha256.is_some());
    }
    for path in ["../fixture.png", "unknown.png"] {
        assert!(matches!(
            ask(
                &mut client,
                Request::PreviewChange {
                    target: ChangePreviewTarget::Turn {
                        session_id: id.clone(),
                        request_id: "image-r1".into()
                    },
                    path: path.into(),
                    before: false,
                    offset: 0
                }
            )
            .await,
            Response::Error { .. }
        ));
    }
    let Response::History { events, .. } = ask(
        &mut client,
        Request::History {
            session_id: id,
            before: None,
        },
    )
    .await
    else {
        panic!()
    };
    assert!(events.iter().any(|e|matches!(&e.event,EventKind::ToolResult{content,..} if content[1]["data_base64"].is_string())));
}
#[tokio::test]
async fn ordinary_directory_turn_changes_survive_followup_and_reconnect() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let root = project.path().canonicalize().unwrap();
    std::fs::write(root.join("task.txt"), "existing\n").unwrap();
    let id = session(&mut client, &root).await;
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
    send(&mut client, &id, "empty", "identity").await;
    let events = wait(&mut client, &id, Status::Completed).await;
    assert!(events.iter().any(|e| matches!(&e.event, EventKind::TurnChanges {changes} if changes.request_id == "empty" && changes.summary.entries.is_empty() && changes.summary.unavailable.is_none() && !changes.background_pending)));
    for (request_id, prompt) in [
        ("ordinary-r1", "task-edit"),
        ("ordinary-r2", "task-edit-second"),
    ] {
        assert!(matches!(
            send(&mut client, &id, request_id, prompt).await,
            Response::Accepted { duplicate: false }
        ));
        wait(&mut client, &id, Status::Completed).await;
        let Response::TurnChanges { changes } = ask(
            &mut client,
            Request::TurnChangeSummary {
                path: None,
                offset: None,
                session_id: id.clone(),
                request_id: request_id.into(),
            },
        )
        .await
        else {
            panic!()
        };
        assert_eq!(changes.summary.entries.len(), 1);
        assert_eq!(changes.summary.entries[0].path, "task.txt");
        assert!(changes.summary.unavailable.is_none());
        assert!(
            !changes.background_pending,
            "busy session telemetry is not a background task"
        );
    }
    let mut reconnect = host.client().await;
    let Response::Content { text, .. } = ask(
        &mut reconnect,
        Request::TurnChangeDiff {
            session_id: id.clone(),
            request_id: "ordinary-r1".into(),
            path: "task.txt".into(),
        },
    )
    .await
    else {
        panic!()
    };
    assert!(
        text.contains("-existing")
            && text.contains("+agent change")
            && !text.contains("third line")
    );
    assert!(matches!(
        send(&mut reconnect, &id, "ordinary-r2", "task-edit-second").await,
        Response::Accepted { duplicate: true }
    ));
    let Response::TurnChanges { changes } = ask(
        &mut reconnect,
        Request::UndoTurnChanges {
            session_id: id.clone(),
            request_id: "ordinary-r2".into(),
        },
    )
    .await
    else {
        panic!()
    };
    assert_eq!(changes.undo, latte_work_protocol::TurnUndoStatus::Reverted);
    assert_eq!(
        std::fs::read_to_string(root.join("task.txt")).unwrap(),
        "agent change\nsecond line\n"
    );
}

#[tokio::test]
async fn turn_changes_freeze_each_request_and_undo_rejects_conflicts_then_reconciles_once() {
    use latte_work_protocol::TurnUndoStatus;
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let root = project.path().canonicalize().unwrap();
    assert!(
        Command::new("git")
            .current_dir(&root)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(root.join(".gitignore"), "fixture-agent-pid\n").unwrap();
    std::fs::write(root.join("task.txt"), "existing dirty\n").unwrap();
    let id = session(&mut client, &root).await;
    let summary = |request_id: &str| Request::TurnChangeSummary {
        path: None,
        offset: None,
        session_id: id.clone(),
        request_id: request_id.into(),
    };
    let diff = |request_id: &str| Request::TurnChangeDiff {
        session_id: id.clone(),
        request_id: request_id.into(),
        path: "task.txt".into(),
    };
    let undo = |request_id: &str| Request::UndoTurnChanges {
        session_id: id.clone(),
        request_id: request_id.into(),
    };
    let latest = || Request::LastTurnChanges {
        offset: None,
        path: None,
        session_id: id.clone(),
    };
    assert!(matches!(
        ask(&mut client, latest()).await,
        Response::LastTurnChanges { changes: None }
    ));
    send(&mut client, &id, "turn-r1", "task-edit").await;
    let events = wait(&mut client, &id, Status::Completed).await;
    assert!(events.iter().any(|e| matches!(&e.event,EventKind::TurnChanges { changes } if changes.request_id=="turn-r1" && changes.summary.entries.len()==1)));
    let Response::Content { text: first, .. } = ask(&mut client, diff("turn-r1")).await else {
        panic!()
    };
    assert!(first.contains("-existing dirty") && first.contains("+agent change"));
    assert!(matches!(
        send(&mut client, &id, "turn-r1", "task-edit").await,
        Response::Accepted { duplicate: true }
    ));
    send(&mut client, &id, "turn-r2", "task-edit-second").await;
    wait(&mut client, &id, Status::Completed).await;
    let Response::TurnChanges { changes } = ask(&mut client, summary("turn-r2")).await else {
        panic!()
    };
    assert_eq!((changes.summary.added, changes.summary.removed), (1, 2));
    assert_eq!(changes.summary.entries.len(), 1);
    let mut reconnect = host.client().await;
    let Response::Content { text, .. } = ask(&mut reconnect, diff("turn-r1")).await else {
        panic!()
    };
    assert_eq!(text, first, "old diff must not read the latest workspace");
    assert!(matches!(
        ask(&mut reconnect, undo("turn-r1")).await,
        Response::Error { .. }
    ));
    std::fs::write(root.join("task.txt"), "external writer\n").unwrap();
    assert!(matches!(
        ask(&mut reconnect, undo("turn-r2")).await,
        Response::Error { .. }
    ));
    assert_eq!(
        std::fs::read_to_string(root.join("task.txt")).unwrap(),
        "external writer\n"
    );
    std::fs::write(root.join("task.txt"), "third line\n").unwrap();
    let index_before = Command::new("git")
        .current_dir(&root)
        .args(["ls-files", "--stage"])
        .output()
        .unwrap()
        .stdout;
    let Response::Session { session } = ask(
        &mut client,
        Request::Session {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!()
    };
    let terminal_id = uuid::Uuid::new_v4().to_string();
    ask(
        &mut client,
        Request::CreateTerminal {
            project_id: session.project_id,
            terminal_id: terminal_id.clone(),
            cols: 80,
            rows: 24,
            session_id: None,
            repo_path: None,
            cwd: None,
        },
    )
    .await;
    assert!(matches!(
        ask(&mut reconnect, undo("turn-r2")).await,
        Response::Error { .. }
    ));
    ask(&mut client, Request::CloseTerminal { terminal_id }).await;
    let Response::TurnChanges { changes } = ask(&mut reconnect, undo("turn-r2")).await else {
        panic!()
    };
    assert_eq!(changes.undo, TurnUndoStatus::Reverted);
    assert_eq!(
        std::fs::read_to_string(root.join("task.txt")).unwrap(),
        "agent change\nsecond line\n"
    );
    assert_eq!(
        Command::new("git")
            .current_dir(&root)
            .args(["ls-files", "--stage"])
            .output()
            .unwrap()
            .stdout,
        index_before
    );
    std::fs::write(root.join("task.txt"), "post-undo manual edit\n").unwrap();
    let Response::TurnChanges { changes } = ask(&mut reconnect, undo("turn-r2")).await else {
        panic!()
    };
    assert_eq!(changes.undo, TurnUndoStatus::Reverted);
    assert_eq!(
        std::fs::read_to_string(root.join("task.txt")).unwrap(),
        "post-undo manual edit\n"
    );
    let Response::Content { text, .. } = ask(&mut reconnect, diff("turn-r2")).await else {
        panic!()
    };
    assert!(text.contains("-agent change") && text.contains("+third line"));
    assert!(
        matches!(ask(&mut reconnect, latest()).await, Response::LastTurnChanges { changes: Some(changes) } if changes.request_id=="turn-r2" && changes.undo==TurnUndoStatus::Reverted && changes.summary.added==1 && changes.summary.removed==2)
    );
    assert!(matches!(
        ask(
            &mut reconnect,
            Request::LastTurnChanges {
                offset: None,
                path: None,
                session_id: "missing".into()
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut reconnect,
            Request::TurnChangeSummary {
                path: None,
                offset: None,
                session_id: "another-session".into(),
                request_id: "turn-r1".into()
            }
        )
        .await,
        Response::Error { .. }
    ));
}

#[tokio::test]
async fn git_review_wire_preserves_scope_and_branch_snapshot_after_reconnect() {
    use latte_work_protocol::GitReviewScope;
    let host = Host::start().await;
    let mut client = host.client().await;
    let root = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(root.path())
                .output()
                .unwrap()
                .status
                .success()
        );
    };
    run(&["init", "-q", "-b", "main"]);
    run(&["config", "user.name", "Fixture"]);
    run(&["config", "user.email", "fixture@example.test"]);
    std::fs::write(root.path().join("file.txt"), "original\n").unwrap();
    run(&["add", "."]);
    run(&["commit", "-qm", "base"]);
    run(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    run(&["checkout", "-qb", "feature"]);
    std::fs::write(root.path().join("file.txt"), "committed\n").unwrap();
    run(&["add", "."]);
    run(&["commit", "-qm", "feature"]);
    std::fs::write(root.path().join("file.txt"), "working\nextra\n").unwrap();
    let Response::Project { project } = ask(
        &mut client,
        Request::AddProject {
            path: root.path().to_string_lossy().into(),
            name: None,
        },
    )
    .await
    else {
        panic!()
    };
    let Response::GitInfo { info } = ask(
        &mut client,
        Request::GitInfo {
            project_id: project.id.clone(),
            repo_path: None,
        },
    )
    .await
    else {
        panic!()
    };
    assert_eq!(info.branch.as_deref(), Some("feature"));
    assert_eq!(
        info.default_base.as_deref(),
        Some("refs/remotes/origin/main")
    );
    let Response::GitReview { review } = ask(
        &mut client,
        Request::GitReview {
            project_id: project.id.clone(),
            scope: GitReviewScope::Branch,
            base: None,
            repo_path: None,
            ack_rev: None,
        },
    )
    .await
    else {
        panic!()
    };
    assert_eq!((review.added, review.removed), (1, 1));
    let Response::GitCommits {
        head,
        commits,
        has_more: false,
    } = ask(
        &mut client,
        Request::GitCommits {
            project_id: project.id.clone(),
            head: None,
            offset: 0,
            repo_path: None,
        },
    )
    .await
    else {
        panic!()
    };
    assert_eq!(commits.len(), 2);
    assert_eq!(commits[0].subject, "feature");
    assert_eq!(head.as_deref(), Some(commits[0].oid.as_str()));
    let Response::GitReview { review: committed } = ask(
        &mut client,
        Request::GitReview {
            project_id: project.id.clone(),
            scope: GitReviewScope::Commit,
            base: Some(commits[0].oid.clone()),
            repo_path: None,
            ack_rev: None,
        },
    )
    .await
    else {
        panic!()
    };
    assert_eq!((committed.added, committed.removed), (1, 1));
    let Response::GitReview {
        review: root_commit,
    } = ask(
        &mut client,
        Request::GitReview {
            project_id: project.id.clone(),
            scope: GitReviewScope::Commit,
            base: Some(commits[1].oid.clone()),
            repo_path: None,
            ack_rev: None,
        },
    )
    .await
    else {
        panic!()
    };
    assert!(root_commit.base.is_none());
    assert!(
        matches!(ask(&mut client, Request::GitReviewDiff { project_id: project.id.clone(), scope: GitReviewScope::Commit, base: None, head: root_commit.head, path: "file.txt".into(), full_context: false, repo_path: None }).await, Response::Content { text, .. } if text.contains("+original"))
    );
    let mut reconnect = host.client().await;
    run(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let request = |path: &str| Request::GitReviewDiff {
        project_id: project.id.clone(),
        scope: GitReviewScope::Branch,
        base: review.base.clone(),
        head: review.head.clone(),
        path: path.into(),
        full_context: false,
        repo_path: None,
    };
    assert!(
        matches!(ask(&mut reconnect,request("file.txt")).await,Response::Content{text,truncated:false} if text.contains("+committed")&&!text.contains("+working"))
    );
    assert!(matches!(
        ask(&mut reconnect, request("../outside")).await,
        Response::Error { .. }
    ));
    let Response::GitReview { review } = ask(
        &mut reconnect,
        Request::GitReview {
            project_id: project.id.clone(),
            scope: GitReviewScope::Worktree,
            base: None,
            repo_path: None,
            ack_rev: None,
        },
    )
    .await
    else {
        panic!()
    };
    assert_eq!((review.added, review.removed), (2, 1));
    assert!(matches!(
        ask(
            &mut reconnect,
            Request::GitReview {
                project_id: project.id,
                scope: GitReviewScope::Branch,
                base: Some("--output=/tmp/escape".into()),
                repo_path: None,
                ack_rev: None,
            }
        )
        .await,
        Response::Error { .. }
    ));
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
            provider: Some(latte_work_protocol::TurnProvider::Cli),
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
        provider: Some(latte_work_protocol::TurnProvider::Cli),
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
        assert!(serde_json::to_vec(&response).unwrap().len() < latte_work_protocol::MAX_FRAME);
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
        matches!(latte_work_client::request_with_app_provider(&target,read(Some(found[found.len()-2].seq),Some("native".into())),|_|async {Ok(None)}).await.unwrap(),Response::SubagentHistory{events,..} if events.iter().any(|e|matches!(&e.event,EventKind::Text{text} if text==&expected)))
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
async fn user_questions_are_not_permissions_and_answers_are_bound_single_use_and_persisted() {
    use latte_work_protocol::QuestionAnswer;
    let host = Host::start().await;
    let mut client = host.client().await;
    let root = tempfile::tempdir().unwrap();
    let sid = session(&mut client, root.path()).await;
    let send_question = |request_id: String| Request::Send {
        permission_mode: Some("bypassPermissions".into()),
        provider: None,
        session_id: sid.clone(),
        request_id,
        text: "ask-user".into(),
        model: None,
        effort: None,
    };
    assert!(matches!(
        ask(&mut client, send_question(uuid::Uuid::new_v4().to_string())).await,
        Response::Accepted { .. }
    ));
    let waiting = wait(&mut client, &sid, Status::Waiting).await;
    assert!(
        !waiting
            .iter()
            .any(|e| matches!(e.event, EventKind::Approval { .. }))
    );
    let public = waiting
        .iter()
        .find_map(|e| {
            if let EventKind::Question {
                request_id,
                questions,
                tool_use_id,
            } = &e.event
            {
                assert_eq!(questions.len(), 2);
                assert_eq!(tool_use_id.as_deref(), Some("question-tool"));
                Some(request_id.clone())
            } else {
                None
            }
        })
        .unwrap();
    assert!(matches!(
        ask(
            &mut client,
            Request::Approve {
                session_id: sid.clone(),
                request_id: public.clone(),
                allow: true
            }
        )
        .await,
        Response::Error { .. }
    ));
    let answer = |answers| Request::AnswerQuestion {
        session_id: sid.clone(),
        request_id: public.clone(),
        answers,
    };
    assert!(matches!(
        ask(&mut client, answer(Some(vec![]))).await,
        Response::Error { .. }
    ));
    let answers = vec![
        QuestionAnswer {
            question_id: "q0".into(),
            option_indices: vec![1],
            text: None,
        },
        QuestionAnswer {
            question_id: "q1".into(),
            option_indices: vec![0, 1],
            text: Some("Extra".into()),
        },
    ];
    let mut invalid = answers.clone();
    invalid[0].option_indices = vec![0, 1];
    assert!(matches!(
        ask(&mut client, answer(Some(invalid))).await,
        Response::Error { .. }
    ));
    let other = session(&mut client, root.path()).await;
    assert!(matches!(
        ask(
            &mut client,
            Request::AnswerQuestion {
                session_id: other,
                request_id: public.clone(),
                answers: Some(answers.clone())
            }
        )
        .await,
        Response::Error { .. }
    ));
    wait(&mut client, &sid, Status::Waiting).await;
    let mut reconnect = host.client().await;
    assert!(matches!(
        ask(&mut reconnect, answer(Some(answers))).await,
        Response::Ok
    ));
    let events = wait(&mut reconnect, &sid, Status::Completed).await;
    assert!(events.iter().any(|e| matches!(&e.event, EventKind::QuestionResolved { request_id, answers: Some(answers) } if request_id==&public && answers.len()==2)));
    let values: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.path().join("question-answers.json")).unwrap())
            .unwrap();
    assert_eq!(values["How much detail?"], "Detailed");
    assert_eq!(values["Which sections?"], "Intro, Conclusion, Extra");
    assert!(matches!(
        ask(&mut reconnect, answer(None)).await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut reconnect,
            send_question(uuid::Uuid::new_v4().to_string())
        )
        .await,
        Response::Accepted { .. }
    ));
    let next = wait(&mut reconnect, &sid, Status::Waiting).await;
    let second = next
        .iter()
        .rev()
        .find_map(|e| {
            if let EventKind::Question { request_id, .. } = &e.event {
                Some(request_id.clone())
            } else {
                None
            }
        })
        .unwrap();
    assert_ne!(public, second);
    assert!(matches!(
        ask(
            &mut reconnect,
            Request::AnswerQuestion {
                session_id: sid.clone(),
                request_id: second,
                answers: None
            }
        )
        .await,
        Response::Ok
    ));
    let events = wait(&mut reconnect, &sid, Status::Completed).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.event, EventKind::Text { text } if text=="QUESTION_SKIPPED"))
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.event, EventKind::User { .. }))
            .count(),
        2
    );
}

#[tokio::test]
async fn message_image_preview_reads_without_persisting_reference_grants() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    let Response::Events { session: task, .. } = ask(
        &mut client,
        Request::Poll {
            session_id: id.clone(),
            after: 0.0,
        },
    )
    .await
    else {
        panic!("session");
    };
    let outside = tempfile::tempdir().unwrap();
    let png = b"\x89PNG\r\n\x1a\n";
    let image = outside
        .path()
        .canonicalize()
        .unwrap()
        .join("二维码 截图.png");
    std::fs::write(&image, png).unwrap();
    let text = outside.path().canonicalize().unwrap().join("notes.txt");
    std::fs::write(&text, b"plain notes").unwrap();
    let preview = |path: String, offset| Request::PreviewMessageImage {
        project_id: task.project_id.clone(),
        path,
        offset,
    };
    // An outside path renders without any explicit grant.
    let Response::SourcePreview {
        data,
        mime_type,
        size,
        next,
        has_more,
        ..
    } = ask(
        &mut client,
        preview(image.to_string_lossy().into_owned(), 0),
    )
    .await
    else {
        panic!("image preview");
    };
    assert_eq!(data, png);
    assert_eq!(mime_type, "image/png");
    assert!(!has_more);
    assert_eq!(next, size);
    // The read left no persisted grant behind: the same path stays rejected
    // for the regular source preview, so reopening history cannot resurrect
    // access that the user revoked or never gave.
    assert!(matches!(
        ask(
            &mut client,
            Request::PreviewSource {
                project_id: task.project_id.clone(),
                session_id: Some(id.clone()),
                path: image.to_string_lossy().into_owned(),
                offset: 0,
            }
        )
        .await,
        Response::Error { .. }
    ));
    // Non-image payloads are refused before any bytes leave the host.
    assert!(matches!(
        ask(&mut client, preview(text.to_string_lossy().into_owned(), 0)).await,
        Response::Error { .. }
    ));
    // Relative targets never resolve: replies carry absolute paths only.
    assert!(matches!(
        ask(&mut client, preview("notes.txt".into(), 0)).await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut client,
            Request::PreviewMessageImage {
                project_id: task.project_id.clone(),
                path: String::new(),
                offset: 0,
            }
        )
        .await,
        Response::Error { .. }
    ));
}

#[tokio::test]
async fn compact_and_legacy_reference_prompts_persist_and_preview_on_the_owning_host() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    let Response::Events { session: task, .. } = ask(
        &mut client,
        Request::Poll {
            session_id: id.clone(),
            after: 0.0,
        },
    )
    .await
    else {
        panic!("session");
    };
    let outside = tempfile::tempdir().unwrap();
    let png = b"\x89PNG\r\n\x1a\n";
    let paths = [
        outside
            .path()
            .canonicalize()
            .unwrap()
            .join("图 \"compact\".png"),
        outside.path().canonicalize().unwrap().join("legacy.png"),
    ];
    let markers = [
        "\n\n引用（相对项目；绝对路径在当前主机，按现有权限读取）：\n",
        "\n\n文件引用（相对路径基于当前项目根目录；绝对路径位于当前执行主机。仅引用路径，按当前权限读取）：\n",
    ];
    for (index, path) in paths.iter().enumerate() {
        std::fs::write(path, png).unwrap();
        let preview = || Request::PreviewSource {
            project_id: task.project_id.clone(),
            session_id: Some(id.clone()),
            path: path.to_string_lossy().into_owned(),
            offset: 0,
        };
        assert!(matches!(
            ask(&mut client, preview()).await,
            Response::Error { .. }
        ));
        let text = format!(
            "查看图片{}{}",
            markers[index],
            serde_json::json!([{"path":path,"type":"file","name":"original.png","kind":"image"}])
        );
        send(&mut client, &id, &format!("image-ref-{index}"), &text).await;
        wait(&mut client, &id, Status::Completed).await;
        let mut reconnect = host.client().await;
        assert!(
            matches!(ask(&mut reconnect, Request::History { session_id:id.clone(), before:None }).await,
            Response::History { events, .. } if events.iter().any(|event| matches!(&event.event, EventKind::User { text: saved, .. } if saved == &text)))
        );
        assert!(
            matches!(ask(&mut reconnect, Request::Sources { session_id:id.clone() }).await,
            Response::Sources { entries, .. } if entries.iter().any(|source| source.path.as_deref() == path.to_str() && source.name == "original.png"))
        );
        assert!(matches!(ask(&mut reconnect, preview()).await,
            Response::SourcePreview { data, mime_type, has_more, .. } if data == png && mime_type == "image/png" && !has_more));
    }
}

#[tokio::test]
async fn skill_metadata_is_host_local_read_only_and_preview_requires_explicit_reference() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let root = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    std::fs::write(external.path().join("SKILL.md"), "---\nname: Review\ndescription: Inspect changes with evidence.\n---\n!`touch SHOULD_NOT_RUN`\n").unwrap();
    let skills = root.path().join(".claude/skills");
    std::fs::create_dir_all(&skills).unwrap();
    std::os::unix::fs::symlink(external.path(), skills.join("fixture-review")).unwrap();
    let Response::Project { project } = ask(
        &mut client,
        Request::AddProject {
            path: root.path().to_string_lossy().into_owned(),
            name: None,
        },
    )
    .await
    else {
        panic!("project")
    };
    let Response::Session { session } = ask(
        &mut client,
        Request::CreateSession {
            project_id: project.id.clone(),
            agent: "claude".into(),
        },
    )
    .await
    else {
        panic!("session")
    };
    let Response::SkillInfo { skill: Some(info) } = ask(
        &mut client,
        Request::SkillInfo {
            provider: None,
            session_id: session.id.clone(),
            name: "fixture-review".into(),
        },
    )
    .await
    else {
        panic!("metadata")
    };
    assert_eq!(info.name, "Review");
    assert_eq!(info.description, "Inspect changes with evidence.");
    let file = Path::new(&info.directory)
        .join("SKILL.md")
        .to_string_lossy()
        .into_owned();
    assert!(matches!(
        ask(
            &mut client,
            Request::PreviewSource {
                project_id: project.id.clone(),
                session_id: Some(session.id.clone()),
                path: file.clone(),
                offset: 0
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut client,
            Request::ResolveReference {
                project_id: project.id.clone(),
                path: info.directory.clone()
            }
        )
        .await,
        Response::FileReference { .. }
    ));
    assert!(matches!(
        ask(
            &mut client,
            Request::PreviewSource {
                project_id: project.id.clone(),
                session_id: Some(session.id.clone()),
                path: info.directory,
                offset: 0
            }
        )
        .await,
        Response::SourceDirectory { .. }
    ));
    assert!(matches!(
        ask(
            &mut client,
            Request::PreviewSource {
                project_id: project.id.clone(),
                session_id: Some(session.id.clone()),
                path: file,
                offset: 0
            }
        )
        .await,
        Response::SourcePreview { .. }
    ));
    let outside = tempfile::NamedTempFile::new().unwrap();
    std::os::unix::fs::symlink(outside.path(), external.path().join("escape")).unwrap();
    assert!(matches!(
        ask(
            &mut client,
            Request::PreviewSource {
                project_id: project.id,
                session_id: Some(session.id.clone()),
                path: external
                    .path()
                    .join("escape")
                    .to_string_lossy()
                    .into_owned(),
                offset: 0
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut client,
            Request::SkillInfo {
                provider: None,
                session_id: session.id.clone(),
                name: "../../secret".into()
            }
        )
        .await,
        Response::Error { .. }
    ));
    let Response::History {
        events, session, ..
    } = ask(
        &mut client,
        Request::History {
            session_id: session.id,
            before: None,
        },
    )
    .await
    else {
        panic!("history")
    };
    assert!(events.is_empty());
    assert_eq!(session.agent_session_open, Some(false));
    assert!(!root.path().join("SHOULD_NOT_RUN").exists());
}

#[tokio::test]
async fn external_preview_scopes_are_canonical_project_scoped_and_revocable_after_restart() {
    let mut host = Host::start().await;
    let mut c = host.client().await;
    let root = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("report.md"), "report body").unwrap();
    std::fs::write(outside.path().join("sibling.md"), "sibling body").unwrap();
    std::os::unix::fs::symlink(outside.path(), root.path().join("linked-docs")).unwrap();
    let id = session(&mut c, root.path()).await;
    let Response::Session { session } = ask(&mut c, Request::Session { session_id: id }).await
    else {
        panic!("session")
    };
    let project = session.project_id;
    let Response::Project { project: other } = ask(
        &mut c,
        Request::AddProject {
            path: other.path().to_string_lossy().into_owned(),
            name: None,
        },
    )
    .await
    else {
        panic!("project")
    };
    let canonical = std::fs::canonicalize(outside.path()).unwrap();
    let file = canonical.join("report.md").to_string_lossy().into_owned();
    let directory = canonical.to_string_lossy().into_owned();
    let preview = |project_id: &str, path: &str| Request::PreviewSource {
        project_id: project_id.into(),
        session_id: None,
        path: path.into(),
        offset: 0,
    };
    assert!(matches!(
        ask(&mut c, preview(&project, &file)).await,
        Response::Error { .. }
    ));
    assert!(
        matches!(ask(&mut c, Request::ResolveReference { project_id: project.clone(), path: root.path().join("linked-docs/report.md").to_string_lossy().into_owned() }).await,
        Response::FileReference {entry} if entry.path==file && !entry.directory)
    );
    assert!(
        matches!(ask(&mut c, Request::ReferenceAccess { project_id: project.clone() }).await,
        Response::ReferenceAccess {entries,truncated:false} if entries.len()==1 && entries[0].path==file && !entries[0].directory)
    );
    assert!(matches!(
        ask(&mut c, preview(&project, &file)).await,
        Response::SourcePreview { .. }
    ));
    assert!(matches!(
        ask(&mut c, preview(&project, &directory)).await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(&mut c, preview(&other.id, &file)).await,
        Response::Error { .. }
    ));
    // Another project's idempotent deletion cannot remove this project's grant.
    assert!(matches!(
        ask(
            &mut c,
            Request::RevokeReferenceAccess {
                project_id: other.id.clone(),
                path: file.clone()
            }
        )
        .await,
        Response::Ok
    ));
    assert!(matches!(
        ask(&mut c, preview(&project, &file)).await,
        Response::SourcePreview { .. }
    ));
    ask(
        &mut c,
        Request::RevokeReferenceAccess {
            project_id: project.clone(),
            path: root
                .path()
                .join("linked-docs/./report.md")
                .to_string_lossy()
                .into_owned(),
        },
    )
    .await;
    assert!(matches!(
        ask(&mut c, preview(&project, &file)).await,
        Response::Error { .. }
    ));
    assert!(
        matches!(ask(&mut c, Request::ResolveReference { project_id: project.clone(), path: root.path().join("linked-docs").to_string_lossy().into_owned() }).await,
        Response::FileReference {entry} if entry.path==directory && entry.directory)
    );
    let sibling = canonical.join("sibling.md").to_string_lossy().into_owned();
    assert!(matches!(
        ask(&mut c, preview(&project, &sibling)).await,
        Response::SourcePreview { .. }
    ));
    let escape = tempfile::NamedTempFile::new().unwrap();
    std::os::unix::fs::symlink(escape.path(), outside.path().join("escape.md")).unwrap();
    assert!(matches!(
        ask(
            &mut c,
            preview(&project, &canonical.join("escape.md").to_string_lossy())
        )
        .await,
        Response::Error { .. }
    ));
    drop(c);
    kill(Pid::from_raw(host.process.id() as i32), Signal::SIGINT).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while host.process.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "server did not shut down");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    host.process = Command::new(env!("CARGO_BIN_EXE_latte-continue-server"))
        .arg("serve")
        .arg("--state-dir")
        .arg(host.directory.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !host.directory.path().join("control.sock").exists() {
        assert!(Instant::now() < deadline, "restart readiness");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut c = host.client().await;
    assert!(
        matches!(ask(&mut c, Request::ReferenceAccess { project_id: project.clone() }).await,
        Response::ReferenceAccess {entries,truncated:false} if entries.len()==1 && entries[0].path==directory && entries[0].directory)
    );
    assert!(matches!(
        ask(&mut c, preview(&project, &sibling)).await,
        Response::SourcePreview { .. }
    ));
    std::fs::remove_dir_all(outside.path()).unwrap();
    assert!(matches!(
        ask(
            &mut c,
            Request::RevokeReferenceAccess {
                project_id: project.clone(),
                path: directory
            }
        )
        .await,
        Response::Ok
    ));
    let mut reconnect = host.client().await;
    assert!(
        matches!(ask(&mut reconnect, Request::ReferenceAccess { project_id: project.clone() }).await,
        Response::ReferenceAccess {entries,truncated:false} if entries.is_empty())
    );
    // Recreating the same pathname does not recreate a revoked grant.
    std::fs::create_dir_all(outside.path()).unwrap();
    std::fs::write(outside.path().join("sibling.md"), "replacement body").unwrap();
    assert!(matches!(
        ask(&mut reconnect, preview(&project, &sibling)).await,
        Response::Error { .. }
    ));
}

async fn queue_send(c: &mut Client, id: &str, request: &str, text: &str) -> Response {
    ask(
        c,
        Request::SendQueued {
            session_id: id.into(),
            request_id: request.into(),
            text: text.into(),
            model: None,
            effort: None,
            permission_mode: None,
            provider: Some(latte_work_protocol::TurnProvider::Cli),
        },
    )
    .await
}
async fn queue_until(c: &mut Client, id: &str, count: usize) -> Vec<latte_work_protocol::Event> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let Response::Events {
            events, session, ..
        } = ask(
            c,
            Request::Poll {
                session_id: id.into(),
                after: 0.0,
            },
        )
        .await
        else {
            panic!("poll");
        };
        if events
            .iter()
            .filter(|e| matches!(e.event, EventKind::User { .. }))
            .count()
            == count
            && session.status == Status::Completed
        {
            return events;
        }
        assert!(
            Instant::now() < deadline,
            "queued execution deadline: {:?}",
            session.status
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
#[tokio::test]
async fn message_queue_continues_foreground_while_background_work_stays_alive() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    let queued = |key: &str, model: Option<&str>| Request::SendQueued {
        session_id: id.clone(),
        request_id: key.into(),
        text: "identity".into(),
        model: model.map(str::to_owned),
        effort: None,
        permission_mode: None,
        provider: Some(latte_work_protocol::TurnProvider::Cli),
    };
    send(&mut client, &id, "background-main", "background-held").await;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !project.path().join("background-main-waiting").exists() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let pid = agent_pid(project.path());
    assert!(matches!(
        ask(&mut client, queued("queued-before-result", None)).await,
        Response::MessageQueued { duplicate: false }
    ));
    std::fs::write(project.path().join("background-release-main"), "release").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let background = loop {
        let events = wait(&mut client, &id, Status::Completed).await;
        if let Some(identity) = events.iter().rev().find_map(|event| match &event.event {
            EventKind::Text { text } => serde_json::from_str::<serde_json::Value>(text).ok(),
            _ => None,
        }) {
            assert_eq!(identity["pid"], pid);
            assert_eq!(identity["turns"], 2);
            break identity["background_pid"].as_i64().unwrap() as i32;
        }
        assert!(
            Instant::now() < deadline,
            "queue waited for background completion"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(kill(Pid::from_raw(background), None).is_ok());
    assert!(matches!(
        ask(&mut client, queued("sent-after-result", None)).await,
        Response::Accepted { duplicate: false }
    ));
    let events = wait(&mut client, &id, Status::Completed).await;
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event.event, EventKind::User { .. }))
            .count(),
        3
    );
    assert!(matches!(
        ask(&mut client, queued("sent-after-result", None)).await,
        Response::Accepted { duplicate: true }
    ));
    assert!(
        matches!(ask(&mut client, queued("changed-model", Some("opus"))).await, Response::Error {message,..} if message.contains("请沿用当前配置发送"))
    );
    assert!(
        matches!(ask(&mut client, Request::MessageQueue {session_id:id.clone()}).await, Response::MessageQueue {entries,..} if entries.is_empty())
    );
    assert_eq!(agent_pid(project.path()), pid);
    assert!(kill(Pid::from_raw(background), None).is_ok());
    assert!(matches!(
        ask(
            &mut client,
            Request::CloseAgentSession {
                session_id: id.clone(),
                only_if_idle: Some(true)
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut client,
            Request::CloseAgentSession {
                session_id: id,
                only_if_idle: Some(false)
            }
        )
        .await,
        Response::Ok
    ));
    assert_gone(background).await;
    assert_gone(pid).await;
}
#[tokio::test]
async fn message_queue_accepts_next_turn_while_native_subagent_runs() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    send(&mut client, &id, "spawn-child", "subagents").await;
    wait(&mut client, &id, Status::Completed).await;
    let pid = agent_pid(project.path());
    let response = ask(
        &mut client,
        Request::SendQueued {
            session_id: id.clone(),
            request_id: "next-with-child".into(),
            text: "identity".into(),
            model: None,
            effort: None,
            permission_mode: None,
            provider: Some(latte_work_protocol::TurnProvider::Cli),
        },
    )
    .await;
    assert!(
        matches!(response, Response::Accepted { duplicate: false }),
        "{response:?}"
    );
    let events = wait(&mut client, &id, Status::Completed).await;
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event.event, EventKind::User { .. }))
            .count(),
        2
    );
    assert_eq!(agent_pid(project.path()), pid);
    assert!(
        matches!(ask(&mut client,Request::Subagents {session_id:id.clone(), offset: None}).await,Response::Subagents {tasks,..} if tasks.iter().any(|task|task.status==latte_work_protocol::SubagentStatus::Running))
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
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut client,
            Request::CloseAgentSession {
                session_id: id,
                only_if_idle: Some(false)
            }
        )
        .await,
        Response::Ok
    ));
}
#[tokio::test]
async fn message_queue_pauses_incompatible_config_without_stopping_background_work() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    send(&mut client, &id, "main", "background-held").await;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !project.path().join("background-main-waiting").exists() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let changed = |key: &str| Request::SendQueued {
        session_id: id.clone(),
        request_id: key.into(),
        text: "identity".into(),
        model: Some("opus".into()),
        effort: None,
        permission_mode: None,
        provider: Some(latte_work_protocol::TurnProvider::Cli),
    };
    assert!(matches!(
        ask(&mut client, changed("queued-model-change")).await,
        Response::MessageQueued { duplicate: false }
    ));
    std::fs::write(project.path().join("background-release-main"), "release").unwrap();
    let events = wait(&mut client, &id, Status::Completed).await;
    let pid = agent_pid(project.path());
    let background = events
        .iter()
        .find_map(|event| match &event.event {
            EventKind::Text { text } => text
                .strip_prefix("background:")
                .and_then(|text| text.parse::<i32>().ok()),
            _ => None,
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let response = ask(
            &mut client,
            Request::MessageQueue {
                session_id: id.clone(),
            },
        )
        .await;
        if let Response::MessageQueue {
            entries,
            paused: true,
            reason: Some(reason),
        } = response
            && reason.contains("请沿用当前配置发送")
        {
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].request_id, "queued-model-change");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "incompatible queue did not expose its blocking reason"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        matches!(ask(&mut client,changed("new-model-change")).await,Response::Error {message,..} if message.contains("请沿用当前配置发送"))
    );
    let events = wait(&mut client, &id, Status::Completed).await;
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event.event, EventKind::User { .. }))
            .count(),
        1
    );
    assert_eq!(agent_pid(project.path()), pid);
    assert!(kill(Pid::from_raw(background), None).is_ok());
    assert!(matches!(
        ask(
            &mut client,
            Request::CloseAgentSession {
                session_id: id,
                only_if_idle: Some(false)
            }
        )
        .await,
        Response::Ok
    ));
    assert_gone(background).await;
}
#[tokio::test]
async fn message_queue_is_durable_fifo_editable_and_not_client_driven() {
    let host = Host::start().await;
    let project = tempfile::tempdir().unwrap();
    let mut a = host.client().await;
    let id = session(&mut a, project.path()).await;
    assert!(matches!(
        queue_send(&mut a, &id, "queue-head", "queue-slow").await,
        Response::Accepted { duplicate: false }
    ));
    assert!(matches!(
        queue_send(&mut a, &id, "queue-a", "hello-a").await,
        Response::MessageQueued { duplicate: false }
    ));
    let mut b = host.client().await;
    assert!(matches!(
        queue_send(&mut b, &id, "queue-b", "hello-b").await,
        Response::MessageQueued { duplicate: false }
    ));
    assert!(matches!(
        queue_send(&mut b, &id, "queue-c", "hello-c").await,
        Response::MessageQueued { duplicate: false }
    ));
    assert!(matches!(
        queue_send(&mut b, &id, "queue-a", "hello-a").await,
        Response::MessageQueued { duplicate: true }
    ));
    assert!(matches!(
        queue_send(&mut b, &id, "queue-a", "changed").await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut b,
            Request::EditQueuedMessage {
                session_id: id.clone(),
                request_id: "queue-b".into(),
                revision: 0,
                text: "hello-b-edited".into()
            }
        )
        .await,
        Response::MessageQueue { .. }
    ));
    assert!(matches!(
        ask(
            &mut a,
            Request::EditQueuedMessage {
                session_id: id.clone(),
                request_id: "queue-b".into(),
                revision: 0,
                text: "stale edit".into()
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut b,
            Request::CancelQueuedMessage {
                session_id: id.clone(),
                request_id: "queue-c".into(),
                revision: 0
            }
        )
        .await,
        Response::MessageQueue { .. }
    ));
    assert!(matches!(
        queue_send(&mut b, &id, "queue-c", "hello-c").await,
        Response::Error { .. }
    ));
    let Response::MessageQueue {
        entries,
        paused: false,
        ..
    } = ask(
        &mut b,
        Request::MessageQueue {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!("queue snapshot");
    };
    assert_eq!(
        entries.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
        ["hello-a", "hello-b-edited"]
    );
    let Response::Events { events, .. } = ask(
        &mut b,
        Request::Poll {
            session_id: id.clone(),
            after: 0.0,
        },
    )
    .await
    else {
        panic!("poll");
    };
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.event, EventKind::User { .. }))
            .count(),
        1,
        "pending messages are not executed conversation turns"
    );
    drop(a);
    drop(b);
    std::fs::write(project.path().join("queue-release"), "continue").unwrap();
    let mut observer = host.client().await;
    let events = queue_until(&mut observer, &id, 3).await;
    let turns = events
        .iter()
        .filter_map(|e| match &e.event {
            EventKind::User { request_id, text } => Some((request_id.as_str(), text.as_str())),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        turns,
        [
            ("queue-head", "queue-slow"),
            ("queue-a", "hello-a"),
            ("queue-b", "hello-b-edited")
        ]
    );
    assert!(matches!(
        queue_send(&mut observer, &id, "queue-b", "hello-b").await,
        Response::Accepted { duplicate: true }
    ));
    assert!(matches!(
        ask(
            &mut observer,
            Request::EditQueuedMessage {
                session_id: id.clone(),
                request_id: "queue-b".into(),
                revision: 1,
                text: "too late".into()
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(
        matches!(ask(&mut observer,Request::MessageQueue{session_id:id}).await,Response::MessageQueue{entries,..} if entries.is_empty())
    );
}
#[tokio::test]
async fn message_queue_stop_pauses_and_restart_requires_explicit_resume_without_replay() {
    let mut host = Host::start().await;
    let project = tempfile::tempdir().unwrap();
    let mut c = host.client().await;
    let id = session(&mut c, project.path()).await;
    queue_send(&mut c, &id, "restart-head", "queue-slow").await;
    assert!(matches!(
        queue_send(&mut c, &id, "restart-next", "hello").await,
        Response::MessageQueued { .. }
    ));
    drop(c);
    host.process.kill().unwrap();
    host.process.wait().unwrap();
    host.process = Command::new(env!("CARGO_BIN_EXE_latte-continue-server"))
        .arg("serve")
        .arg("--state-dir")
        .arg(host.directory.path())
        .env("LATTE_WORK_AGENT_ENV", "inherit")
        .env(
            "LATTE_WORK_CLAUDE",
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
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut c = host.client().await;
    assert!(
        matches!(ask(&mut c,Request::MessageQueue{session_id:id.clone()}).await,Response::MessageQueue{entries,paused:true,..} if entries.len()==1)
    );
    let Response::Events { events, .. } = ask(
        &mut c,
        Request::Poll {
            session_id: id.clone(),
            after: 0.0,
        },
    )
    .await
    else {
        panic!("poll");
    };
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.event, EventKind::User { .. }))
            .count(),
        1
    );
    assert!(matches!(
        ask(
            &mut c,
            Request::ResumeMessageQueue {
                session_id: id.clone(),
                provider: Some(latte_work_protocol::TurnProvider::Cli)
            }
        )
        .await,
        Response::MessageQueue { .. }
    ));
    let events = queue_until(&mut c, &id, 2).await;
    assert_eq!(
        events
            .iter()
            .filter(
                |e| matches!(&e.event,EventKind::User{request_id,..} if request_id=="restart-head")
            )
            .count(),
        1
    );
    queue_send(&mut c, &id, "stop-head", "hang").await;
    queue_send(&mut c, &id, "stop-next", "hello").await;
    assert!(matches!(
        ask(
            &mut c,
            Request::Cancel {
                session_id: id.clone()
            }
        )
        .await,
        Response::Ok
    ));
    assert!(
        matches!(ask(&mut c,Request::MessageQueue{session_id:id.clone()}).await,Response::MessageQueue{entries,paused:true,..} if entries.len()==1)
    );
    assert!(matches!(
        ask(
            &mut c,
            Request::ResumeMessageQueue {
                session_id: id.clone(),
                provider: Some(latte_work_protocol::TurnProvider::Cli)
            }
        )
        .await,
        Response::MessageQueue { .. }
    ));
    queue_until(&mut c, &id, 4).await;
}
#[tokio::test]
async fn message_queue_bounds_contents_and_keeps_sessions_isolated() {
    let host = Host::start().await;
    let project = tempfile::tempdir().unwrap();
    let mut c = host.client().await;
    let id = session(&mut c, project.path()).await;
    let other = session(&mut c, project.path()).await;
    queue_send(&mut c, &id, "limit-head", "queue-slow").await;
    for i in 0..16 {
        assert!(matches!(
            queue_send(&mut c, &id, &format!("limit-{i}"), "hello").await,
            Response::MessageQueued { duplicate: false }
        ));
    }
    assert!(matches!(
        queue_send(&mut c, &id, "overflow", "hello").await,
        Response::Error { .. }
    ));
    assert!(
        matches!(ask(&mut c,Request::MessageQueue{session_id:other.clone()}).await,Response::MessageQueue{entries,..} if entries.is_empty())
    );
    assert!(matches!(
        ask(
            &mut c,
            Request::CancelQueuedMessage {
                session_id: other,
                request_id: "limit-0".into(),
                revision: 0
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(
        matches!(ask(&mut c,Request::ClearMessageQueue{session_id:id.clone()}).await,Response::MessageQueue{entries,..} if entries.is_empty())
    );
    assert!(matches!(
        queue_send(&mut c, &id, "limit-0", "hello").await,
        Response::Error { .. }
    ));
    for i in 0..3 {
        assert!(matches!(
            queue_send(&mut c, &id, &format!("large-{i}"), &"x".repeat(128 * 1024)).await,
            Response::MessageQueued { .. }
        ));
    }
    assert!(matches!(
        queue_send(&mut c, &id, "large-overflow", &"x".repeat(128 * 1024)).await,
        Response::Error { .. }
    ));
}

#[tokio::test]
async fn message_queue_credentials_stay_volatile_and_resume_checks_configuration() {
    use latte_work_protocol::{
        Provider, ProviderAuth, ProviderProtocol, ProviderSnapshot, TurnProvider,
    };
    let host = Host::start().await;
    let project = tempfile::tempdir().unwrap();
    let mut c = host.client().await;
    let id = session(&mut c, project.path()).await;
    queue_send(&mut c, &id, "secret-head", "queue-slow").await;
    let snapshot = ProviderSnapshot {
        provider: Provider {
            models_1m: Default::default(),
            id: "queue-api".into(),
            name: "Queue API".into(),
            protocol: ProviderProtocol::AnthropicMessages,
            base_url: "https://example.test".into(),
            model: "fixture-model".into(),
            models: vec![],
            model_labels: Default::default(),
            auth: ProviderAuth::ApiKey,
            has_credential: true,
            revision: "r1".into(),
        },
        credential: "fixture-private-key".into(),
    };
    let queued = Request::SendQueued {
        session_id: id.clone(),
        request_id: "secret-next".into(),
        text: "provider".into(),
        provider: Some(TurnProvider::Snapshot(Box::new(snapshot.clone()))),
        model: None,
        effort: None,
        permission_mode: None,
    };
    let shared = tokio::sync::Mutex::new(host.client().await);
    assert!(matches!(
        latte_work_client::request_with_app_provider(&shared, queued, |_| async {
            Ok(Some(snapshot.clone()))
        })
        .await
        .unwrap(),
        Response::MessageQueued { duplicate: false }
    ));
    let database = rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    let serialized: String = database
        .query_row(
            "SELECT admission || data FROM message_queue WHERE request_id='secret-next'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!serialized.contains("fixture-private-key"));
    drop(database);
    assert!(matches!(
        queue_send(&mut c, &id, "different-provider", "hello").await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut c,
            Request::Cancel {
                session_id: id.clone()
            }
        )
        .await,
        Response::Ok
    ));
    assert!(matches!(
        ask(
            &mut c,
            Request::ResumeMessageQueue {
                session_id: id.clone(),
                provider: Some(TurnProvider::Cli)
            }
        )
        .await,
        Response::Error { .. }
    ));
    let mut rotated = snapshot.clone();
    rotated.credential = "rotated-key".into();
    assert!(matches!(
        ask(
            &mut c,
            Request::ResumeMessageQueue {
                session_id: id.clone(),
                provider: Some(TurnProvider::Snapshot(Box::new(rotated)))
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(
        matches!(ask(&mut c,Request::MessageQueue{session_id:id.clone()}).await,Response::MessageQueue{entries,paused:true,..} if entries.len()==1)
    );
    let resume = Request::ResumeMessageQueue {
        session_id: id.clone(),
        provider: None,
    };
    assert!(matches!(
        latte_work_client::request_with_app_provider(&shared, resume, |_| async {
            Ok(Some(snapshot.clone()))
        })
        .await
        .unwrap(),
        Response::MessageQueue { .. }
    ));
    queue_until(&mut c, &id, 2).await;
}

#[tokio::test]
async fn message_queue_reorder_is_atomic_durable_and_controls_actual_execution() {
    let mut host = Host::start().await;
    let project = tempfile::tempdir().unwrap();
    let mut c = host.client().await;
    let id = session(&mut c, project.path()).await;
    queue_send(&mut c, &id, "sort-head", "queue-slow").await;
    for key in ["sort-a", "sort-b", "sort-c"] {
        assert!(matches!(
            queue_send(&mut c, &id, key, key).await,
            Response::MessageQueued { .. }
        ));
    }
    let reorder = |expected: &[&str], order: &[&str]| Request::ReorderMessageQueue {
        session_id: id.clone(),
        expected: expected.iter().map(|s| (*s).into()).collect(),
        order: order.iter().map(|s| (*s).into()).collect(),
    };
    let original = ["sort-a", "sort-b", "sort-c"];
    let desired = ["sort-c", "sort-a", "sort-b"];
    assert!(matches!(
        ask(&mut c, reorder(&original, &desired)).await,
        Response::MessageQueue { .. }
    ));
    // Reconcile a lost response without applying the move again.
    assert!(matches!(
        ask(&mut c, reorder(&original, &desired)).await,
        Response::MessageQueue { .. }
    ));
    for request in [
        reorder(&original, &["sort-b", "sort-a", "sort-c"]), // stale order
        reorder(&desired, &["sort-c", "sort-a", "sort-a"]),  // duplicate
        reorder(&["sort-c", "sort-a"], &["sort-a", "sort-c"]), // omitted row
        reorder(&desired, &["sort-c", "sort-a", "sort-head"]), // active row
        reorder(&["foreign"], &["foreign"]),
    ] {
        assert!(matches!(ask(&mut c, request).await, Response::Error { .. }));
    }
    drop(c);
    // A fresh socket observes persisted ordering, independent of the drag client.
    let mut c = host.client().await;
    let Response::MessageQueue { entries, .. } = ask(
        &mut c,
        Request::MessageQueue {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!("queue")
    };
    assert_eq!(
        entries
            .iter()
            .map(|e| e.request_id.as_str())
            .collect::<Vec<_>>(),
        desired
    );
    assert!(entries.iter().all(|e| e.revision == 0));
    drop(c);
    host.process.kill().unwrap();
    host.process.wait().unwrap();
    host.process = Command::new(env!("CARGO_BIN_EXE_latte-continue-server"))
        .arg("serve")
        .arg("--state-dir")
        .arg(host.directory.path())
        .env("LATTE_WORK_AGENT_ENV", "inherit")
        .env(
            "LATTE_WORK_CLAUDE",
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
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut c = host.client().await;
    let Response::MessageQueue {
        entries,
        paused: true,
        ..
    } = ask(
        &mut c,
        Request::MessageQueue {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!("paused queue")
    };
    assert_eq!(
        entries
            .iter()
            .map(|e| e.request_id.as_str())
            .collect::<Vec<_>>(),
        desired
    );
    // New admissions append after the saved order, not the original insertion order.
    assert!(matches!(
        queue_send(&mut c, &id, "sort-d", "sort-d").await,
        Response::MessageQueued { .. }
    ));
    ask(
        &mut c,
        Request::ResumeMessageQueue {
            session_id: id.clone(),
            provider: Some(latte_work_protocol::TurnProvider::Cli),
        },
    )
    .await;
    let events = queue_until(&mut c, &id, 5).await;
    let actual = events
        .iter()
        .filter_map(|e| match &e.event {
            EventKind::User { request_id, .. } => Some(request_id.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        actual,
        ["sort-head", "sort-c", "sort-a", "sort-b", "sort-d"]
    );
    assert!(matches!(
        ask(&mut c, reorder(&original, &desired)).await,
        Response::Error { .. }
    ));
}

#[tokio::test]
async fn message_queue_take_restores_exact_content_and_resends_at_tail_with_new_identity() {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut c = host.client().await;
    let id = session(&mut c, root.path()).await;
    queue_send(&mut c, &id, "take-head", "queue-slow").await;
    queue_send(&mut c, &id, "take-a", "original input with refs").await;
    queue_send(&mut c, &id, "take-b", "second").await;
    let take = || Request::TakeQueuedMessage {
        session_id: id.clone(),
        request_id: "take-a".into(),
        revision: 0,
    };
    for _ in 0..2 {
        let Response::QueuedMessageTaken { entry } = ask(&mut c, take()).await else {
            panic!("take")
        };
        assert_eq!(entry.text, "original input with refs");
    }
    assert!(matches!(
        queue_send(&mut c, &id, "take-a", "original input with refs").await,
        Response::Error { message, .. } if message.contains("已取出编辑")
    ));
    assert!(matches!(
        queue_send(&mut c, &id, "take-edited", "edited input with refs").await,
        Response::MessageQueued { .. }
    ));
    let Response::MessageQueue { entries, .. } = ask(
        &mut c,
        Request::MessageQueue {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!("queue")
    };
    assert_eq!(
        entries
            .iter()
            .map(|e| e.request_id.as_str())
            .collect::<Vec<_>>(),
        ["take-b", "take-edited"]
    );
    std::fs::write(root.path().join("queue-release"), "go").unwrap();
    let events = queue_until(&mut c, &id, 3).await;
    let ids = events
        .iter()
        .filter_map(|e| match &e.event {
            EventKind::User { request_id, .. } => Some(request_id.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(ids, ["take-head", "take-b", "take-edited"]);
    assert!(matches!(
        ask(
            &mut c,
            Request::TakeQueuedMessage {
                session_id: id.clone(),
                request_id: "take-b".into(),
                revision: 0
            }
        )
        .await,
        Response::Error { .. }
    ));
}

async fn native_queue_ready(c: &mut Client, id: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let Response::Events { events, .. } = ask(
            c,
            Request::Poll {
                session_id: id.into(),
                after: 0.0,
            },
        )
        .await
        else {
            panic!("poll")
        };
        if events
            .iter()
            .any(|e| matches!(&e.event,EventKind::Text{text} if text=="NATIVE_HEAD_WAITING"))
        {
            return;
        }
        assert!(Instant::now() < deadline, "native queue ready");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
async fn dispatch_queue(c: &mut Client, id: &str, request_id: &str, interrupt: bool) -> Response {
    ask(
        c,
        Request::DispatchQueuedMessage {
            session_id: id.into(),
            request_id: request_id.into(),
            revision: 0,
            interrupt,
            provider: Some(latte_work_protocol::TurnProvider::Cli),
        },
    )
    .await
}
#[tokio::test]
async fn message_queue_native_consumption_persistence_failure_pauses_before_the_next_message() {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut c = host.client().await;
    let id = session(&mut c, root.path()).await;
    queue_send(&mut c, &id, "head", "native-queue-head").await;
    native_queue_ready(&mut c, &id).await;
    queue_send(&mut c, &id, "fail-forwarded", "native-message-first").await;
    queue_send(&mut c, &id, "held-next", "native-message-next").await;
    queue_send(&mut c, &id, "uncertain-tail", "native-message-tail").await;
    dispatch_queue(&mut c, &id, "fail-forwarded", false).await;
    dispatch_queue(&mut c, &id, "uncertain-tail", false).await;
    // Reproduce failure while persisting native consumption, without a
    // production failpoint or a disk-wide failure affecting other tests.
    let db = rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_forwarded_consumption BEFORE UPDATE ON message_queue WHEN OLD.request_id='fail-forwarded' AND OLD.status='forwarded' AND NEW.status='dispatched' BEGIN SELECT RAISE(ABORT, 'consumption fixture failure'); END;").unwrap();
    std::fs::write(root.path().join("native-release"), "go").unwrap();
    let events = wait(&mut c, &id, Status::Failed).await;
    assert!(
        matches!(ask(&mut c, Request::MessageQueue { session_id: id.clone() }).await,
        Response::MessageQueue { entries, paused: true, .. } if entries.len()==1 && entries[0].request_id=="held-next")
    );
    assert!(!events.iter().any(
        |e| matches!(&e.event, EventKind::User { request_id, .. } if request_id=="held-next")
    ));
    assert!(
        events.iter().any(
            |e| matches!(&e.event, EventKind::Notice { text } if text.contains("不会自动重发"))
        )
    );
    // A control round trip is an actor barrier: the previous queue transition
    // must finish before Open replies, without relying on a scheduling grace.
    assert!(matches!(
        ask(
            &mut c,
            Request::OpenAgentSession {
                session_id: id.clone(),
                provider: None
            }
        )
        .await,
        Response::Ok
    ));
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM requests WHERE id='held-next'",
            [],
            |r| r.get::<_, u32>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("native-inputs")).unwrap(),
        "native-message-first\nnative-message-tail\n"
    );
}
#[tokio::test]
async fn message_queue_confirmation_timeout_preserves_the_native_process_and_pending_message() {
    let host = Host::start_with_environment(&[
        ("LATTE_FIXTURE_INTERRUPT_DELAY", std::ffi::OsStr::new("9")),
        (
            "LATTE_FIXTURE_INTERRUPT_RESULT_FIRST",
            std::ffi::OsStr::new("1"),
        ),
    ])
    .await;
    let root = tempfile::tempdir().unwrap();
    let mut c = host.client().await;
    let id = session(&mut c, root.path()).await;
    queue_send(&mut c, &id, "head", "native-queue-head").await;
    native_queue_ready(&mut c, &id).await;
    queue_send(&mut c, &id, "held", "native-message-held").await;
    assert!(
        matches!(dispatch_queue(&mut c, &id, "held", true).await, Response::Error { message, .. } if message.contains("超时"))
    );
    let pid: i32 = std::fs::read_to_string(root.path().join("fixture-agent-pid"))
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        kill(Pid::from_raw(pid), None).is_ok(),
        "confirmation timeout killed the native process"
    );
    assert!(
        matches!(ask(&mut c, Request::Poll { session_id:id.clone(),after:0.0 }).await,
        Response::Events {session,events,..} if session.status!=Status::Failed && !events.iter().any(|e|matches!(&e.event,EventKind::User { request_id,.. } if request_id=="held")))
    );
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        matches!(ask(&mut c, Request::MessageQueue { session_id:id }).await,
        Response::MessageQueue {entries,paused:true,..} if entries.len()==1 && entries[0].request_id=="held")
    );
}

#[tokio::test]
async fn closing_a_session_cancels_pending_immediate_confirmation_without_losing_the_message() {
    let host = Host::start_with_environment(&[
        ("LATTE_FIXTURE_INTERRUPT_DELAY", std::ffi::OsStr::new("9")),
        (
            "LATTE_FIXTURE_INTERRUPT_RESULT_FIRST",
            std::ffi::OsStr::new("1"),
        ),
    ])
    .await;
    let root = tempfile::tempdir().unwrap();
    let mut c = host.client().await;
    let id = session(&mut c, root.path()).await;
    queue_send(&mut c, &id, "head", "native-queue-head").await;
    native_queue_ready(&mut c, &id).await;
    queue_send(&mut c, &id, "pending", "native-message-pending").await;
    let mut sending = host.client().await;
    let sending_id = id.clone();
    let delivery =
        tokio::spawn(
            async move { dispatch_queue(&mut sending, &sending_id, "pending", true).await },
        );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !root.path().join("native-interrupt-pending").exists() {
        assert!(
            Instant::now() < deadline,
            "native interrupt was not received"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // A result can precede interrupt acknowledgement: the session is stopped,
    // but a pending send still makes an idle-only close unsafe. Meanwhile the
    // queue must not synthesize a misleading paused state ("正在发送消息").
    wait(&mut c, &id, Status::Stopped).await;
    assert!(matches!(
        ask(&mut c, Request::MessageQueue { session_id: id.clone() }).await,
        Response::MessageQueue { entries, paused: false, reason: None }
            if entries.len() == 1 && entries[0].request_id == "pending"
    ));
    assert!(matches!(ask(&mut c, Request::CloseAgentSession {
        session_id: id.clone(), only_if_idle: Some(true)
    }).await, Response::Error {message,..} if message.contains("确认后关闭")));
    assert!(
        !delivery.is_finished(),
        "rejected idle close cancelled the pending send"
    );
    assert!(matches!(
        ask(
            &mut c,
            Request::CloseAgentSession {
                session_id: id.clone(),
                only_if_idle: Some(false)
            }
        )
        .await,
        Response::Ok
    ));
    let result = tokio::time::timeout(Duration::from_secs(2), delivery)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(result, Response::Error {message,..} if message=="发送已取消，消息保留在队列")
    );
    assert!(
        matches!(ask(&mut c, Request::MessageQueue { session_id: id.clone() }).await,
        Response::MessageQueue {entries,paused:true,..} if entries.len()==1 && entries[0].request_id=="pending")
    );
    assert!(
        matches!(ask(&mut c, Request::Poll { session_id: id, after: 0.0 }).await,
        Response::Events {events,..} if !events.iter().any(|e| matches!(&e.event,EventKind::User {request_id,..} if request_id=="pending")))
    );
}

#[tokio::test]
async fn message_queue_native_result_only_failure_does_not_drain_host_messages() {
    let host = Host::start_with_environment(&[(
        "LATTE_FIXTURE_QUEUE_RESULT_ONLY_FAILURE",
        std::ffi::OsStr::new("1"),
    )])
    .await;
    let root = tempfile::tempdir().unwrap();
    let mut c = host.client().await;
    let id = session(&mut c, root.path()).await;
    queue_send(&mut c, &id, "head", "native-queue-head").await;
    native_queue_ready(&mut c, &id).await;
    queue_send(&mut c, &id, "native-failed", "native-message-failed").await;
    queue_send(&mut c, &id, "held", "native-message-held").await;
    dispatch_queue(&mut c, &id, "native-failed", false).await;
    let received = Instant::now() + Duration::from_secs(5);
    while !root.path().join("native-inputs").exists() {
        assert!(Instant::now() < received);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    std::fs::write(root.path().join("native-release"), "go").unwrap();
    let events = wait(&mut c, &id, Status::Failed).await;
    // Serialize past result handling and host-queue scheduling.
    assert!(matches!(
        ask(
            &mut c,
            Request::OpenAgentSession {
                session_id: id.clone(),
                provider: None
            }
        )
        .await,
        Response::Ok
    ));
    assert!(
        matches!(ask(&mut c,Request::MessageQueue {session_id:id}).await,Response::MessageQueue {entries,paused:true,..} if entries.len()==1 && entries[0].request_id=="held")
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(&e.event,EventKind::User {request_id,..} if request_id=="held"))
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("native-inputs")).unwrap(),
        "native-message-failed\n"
    );
}

#[tokio::test]
async fn message_queue_native_batch_completion_does_not_invent_another_turn() {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut c = host.client().await;
    let id = session(&mut c, root.path()).await;
    queue_send(&mut c, &id, "batch-head", "native-queue-batch-head").await;
    native_queue_ready(&mut c, &id).await;
    for key in ["batch-a", "batch-b"] {
        queue_send(&mut c, &id, key, "native-message-same-text").await;
        assert!(matches!(
            dispatch_queue(&mut c, &id, key, false).await,
            Response::MessageQueue { .. }
        ));
    }
    let received = Instant::now() + Duration::from_secs(5);
    while std::fs::read_to_string(root.path().join("native-inputs"))
        .unwrap_or_default()
        .lines()
        .count()
        != 2
    {
        assert!(Instant::now() < received, "native batch inputs");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // A native batch consumes both sends but emits only ONE result. Keep the
    // queue empty: another host-held turn must not mask a phantom activation.
    std::fs::write(root.path().join("native-release"), "go").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let events = loop {
        let Response::Events {
            events, session, ..
        } = ask(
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
        if events.iter().filter(|e|matches!(&e.event,EventKind::Text{text} if text=="NATIVE_PROCESSED:native-message-same-text")).count()==2
            && session.status==Status::Completed && session.agent_session_busy==Some(false) {break events;}
        assert!(
            Instant::now() < deadline,
            "batch finished natively but host remained {:?}, busy {:?}",
            session.status,
            session.agent_session_busy
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.event, EventKind::User { .. }))
            .count(),
        1,
        "handoffs were already part of the native turn"
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.event, EventKind::QueuedMessageSent { .. }))
            .count(),
        2
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("native-inputs")).unwrap(),
        "native-message-same-text\nnative-message-same-text\n"
    );
    for key in ["batch-a", "batch-b"] {
        assert!(matches!(
            queue_send(&mut c, &id, key, "native-message-same-text").await,
            Response::Accepted { duplicate: true }
        ));
    }
    assert!(matches!(
        ask(
            &mut c,
            Request::CloseAgentSession {
                session_id: id,
                only_if_idle: Some(true)
            }
        )
        .await,
        Response::Ok
    ));
}

#[tokio::test]
async fn message_queue_default_send_hands_off_now_without_interrupt_and_never_writes_twice() {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut c = host.client().await;
    let id = session(&mut c, root.path()).await;
    queue_send(&mut c, &id, "native-head", "native-queue-head").await;
    native_queue_ready(&mut c, &id).await;
    queue_send(&mut c, &id, "native-a", "native-message-a").await;
    queue_send(&mut c, &id, "native-b", "native-message-b").await;
    queue_send(&mut c, &id, "host-c", "native-message-c").await;
    for key in ["native-b", "native-a"] {
        assert!(matches!(
            dispatch_queue(&mut c, &id, key, false).await,
            Response::MessageQueue { .. }
        ));
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let input = std::fs::read_to_string(root.path().join("native-inputs")).unwrap_or_default();
        if input.lines().count() == 2 {
            assert_eq!(input, "native-message-b\nnative-message-a\n");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "native inputs received while head still running"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!root.path().join("native-interrupts").exists());
    assert!(
        matches!(
            ask(
                &mut c,
                Request::Send {
                    session_id: id.clone(),
                    request_id: "native-head".into(),
                    text: "native-queue-head".into(),
                    model: None,
                    effort: None,
                    permission_mode: None,
                    provider: Some(latte_work_protocol::TurnProvider::Cli)
                }
            )
            .await,
            Response::Accepted { duplicate: true }
        ),
        "legacy retries reconcile before native-backlog admission checks"
    );
    let Response::Events {
        events, session, ..
    } = ask(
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
    assert_eq!(session.status, Status::Running);
    let sent = events
        .iter()
        .filter_map(|e| match &e.event {
            EventKind::QueuedMessageSent { request_id, text } => {
                Some((request_id.as_str(), text.as_str()))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        sent,
        [
            ("native-b", "native-message-b"),
            ("native-a", "native-message-a")
        ]
    );
    assert!(!events.iter().any(|e| matches!(&e.event,EventKind::Notice {text} if text.starts_with("发送给 Agent：") || text=="消息已交给 Agent，等待其处理")), "handoff content belongs in the user bubble, not duplicate prose notices");
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.event, EventKind::User { .. }))
            .count(),
        1,
        "handoff is not execution"
    );
    assert!(matches!(
        dispatch_queue(&mut c, &id, "native-b", false).await,
        Response::Error { .. }
    ));
    assert!(matches!(
        queue_send(&mut c, &id, "native-b", "native-message-b").await,
        Response::Accepted { duplicate: true }
    ));
    drop(c);
    std::fs::write(root.path().join("native-release"), "go").unwrap();
    let mut observer = host.client().await;
    let events = queue_until(&mut observer, &id, 2).await;
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.event, EventKind::QueuedMessageSent { .. }))
            .count(),
        2,
        "delivery replay and execution must not duplicate the original handoff receipts"
    );
    let ids = events
        .iter()
        .filter_map(|e| match &e.event {
            EventKind::User { request_id, .. } => Some(request_id.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(ids, ["native-head", "host-c"]);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(
                e.event,
                EventKind::State {
                    status: Status::Running,
                    ..
                }
            ))
            .count(),
        4,
        "only real native follow-ups and host-held sends start turns"
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("native-inputs")).unwrap(),
        "native-message-b\nnative-message-a\nnative-message-c\n"
    );
}
#[tokio::test]
async fn message_queue_stop_and_send_is_explicit_and_prioritizes_only_the_selected_item() {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut c = host.client().await;
    let id = session(&mut c, root.path()).await;
    queue_send(&mut c, &id, "stop-send-head", "native-queue-head").await;
    native_queue_ready(&mut c, &id).await;
    queue_send(&mut c, &id, "after-a", "native-message-a").await;
    queue_send(&mut c, &id, "priority-b", "native-message-b").await;
    assert!(matches!(
        dispatch_queue(&mut c, &id, "priority-b", true).await,
        Response::MessageQueue { .. }
    ));
    let events = queue_until(&mut c, &id, 3).await;
    let ids = events
        .iter()
        .filter_map(|e| match &e.event {
            EventKind::User { request_id, .. } => Some(request_id.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(ids, ["stop-send-head", "priority-b", "after-a"]);
    assert_eq!(
        std::fs::read_to_string(root.path().join("native-interrupts")).unwrap(),
        "interrupt\n"
    );
    assert!(events.iter().any(|e| matches!(
        e.event,
        EventKind::State {
            status: Status::Stopped,
            ..
        }
    )));
}
#[tokio::test]
async fn message_queue_stop_quarantines_handed_off_messages_without_automatic_replay() {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut c = host.client().await;
    let id = session(&mut c, root.path()).await;
    queue_send(&mut c, &id, "unknown-head", "native-queue-head").await;
    native_queue_ready(&mut c, &id).await;
    queue_send(&mut c, &id, "unknown-sent", "native-message-sent").await;
    queue_send(&mut c, &id, "held", "native-message-held").await;
    assert!(matches!(
        dispatch_queue(&mut c, &id, "unknown-sent", false).await,
        Response::MessageQueue { .. }
    ));
    ask(
        &mut c,
        Request::Cancel {
            session_id: id.clone(),
        },
    )
    .await;
    let events = wait(&mut c, &id, Status::Stopped).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.event,EventKind::Notice{text} if text.contains("不会自动重发")))
    );
    assert!(matches!(
        queue_send(&mut c, &id, "unknown-sent", "native-message-sent").await,
        Response::Accepted { duplicate: true }
    ));
    let Response::MessageQueue {
        entries,
        paused: true,
        ..
    } = ask(
        &mut c,
        Request::MessageQueue {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!("paused queue")
    };
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].request_id, "held");
    ask(
        &mut c,
        Request::ResumeMessageQueue {
            session_id: id.clone(),
            provider: Some(latte_work_protocol::TurnProvider::Cli),
        },
    )
    .await;
    let events = queue_until(&mut c, &id, 2).await;
    assert!(
        !events.iter().any(
            |e| matches!(&e.event,EventKind::User{request_id,..} if request_id=="unknown-sent")
        )
    );
}

#[tokio::test]
async fn message_queue_stop_and_send_after_native_handoff_never_replays_uncertain_inputs() {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut c = host.client().await;
    let id = session(&mut c, root.path()).await;
    queue_send(&mut c, &id, "mixed-head", "native-queue-head").await;
    native_queue_ready(&mut c, &id).await;
    for (key, text) in [
        ("mixed-sent", "native-message-sent"),
        ("mixed-priority", "native-message-priority"),
        ("mixed-held", "native-message-held"),
    ] {
        queue_send(&mut c, &id, key, text).await;
    }
    assert!(matches!(
        dispatch_queue(&mut c, &id, "mixed-sent", false).await,
        Response::MessageQueue { .. }
    ));
    let received_deadline = Instant::now() + Duration::from_secs(5);
    while !std::fs::read_to_string(root.path().join("native-inputs"))
        .unwrap_or_default()
        .contains("native-message-sent")
    {
        assert!(
            Instant::now() < received_deadline,
            "fixture must read the handed-off input before explicit stop"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(matches!(
        dispatch_queue(&mut c, &id, "mixed-priority", true).await,
        Response::MessageQueue { .. }
    ));
    let events = queue_until(&mut c, &id, 3).await;
    let ids = events
        .iter()
        .filter_map(|e| match &e.event {
            EventKind::User { request_id, .. } => Some(request_id.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(ids, ["mixed-head", "mixed-priority", "mixed-held"]);
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.event,EventKind::Notice{text} if text.contains("不会自动重发")))
    );
    let input = std::fs::read_to_string(root.path().join("native-inputs")).unwrap();
    assert_eq!(
        input
            .lines()
            .filter(|s| *s == "native-message-sent")
            .count(),
        1
    );
}

#[tokio::test]
async fn message_queue_desktop_provider_bridge_accepts_both_dispatch_responses() {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut c = host.client().await;
    let id = session(&mut c, root.path()).await;
    queue_send(&mut c, &id, "bridge-head", "native-queue-head").await;
    native_queue_ready(&mut c, &id).await;
    queue_send(&mut c, &id, "bridge-a", "native-message-a").await;
    queue_send(&mut c, &id, "bridge-b", "native-message-b").await;
    let target = tokio::sync::Mutex::new(c);
    for (key, interrupt) in [("bridge-a", false), ("bridge-b", true)] {
        let response = latte_work_client::request_with_app_provider(
            &target,
            Request::DispatchQueuedMessage {
                session_id: id.clone(),
                request_id: key.into(),
                revision: 0,
                interrupt,
                provider: None,
            },
            |agent| async move {
                assert_eq!(agent, "claude");
                Ok(None)
            },
        )
        .await
        .unwrap();
        assert!(
            matches!(response, Response::MessageQueue { .. }),
            "native bridge must accept queue acknowledgement"
        );
    }
    let events = queue_until(&mut *target.lock().await, &id, 2).await;
    let ids = events
        .iter()
        .filter_map(|e| match &e.event {
            EventKind::User { request_id, .. } => Some(request_id.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(ids, ["bridge-head", "bridge-b"]);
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
async fn non_git_summary_error_is_typed_without_disabling_project_reads() {
    use latte_work_protocol::GitReviewScope;
    let host = Host::start().await;
    let mut client = host.client().await;
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("report.md"), "resource\n").unwrap();
    let Response::Project { project } = ask(
        &mut client,
        Request::AddProject {
            path: root.path().to_string_lossy().into(),
            name: None,
        },
    )
    .await
    else {
        panic!("project response")
    };
    for _ in 0..2 {
        match ask(
            &mut client,
            Request::GitReview {
                project_id: project.id.clone(),
                scope: GitReviewScope::Branch,
                base: None,
                repo_path: None,
                ack_rev: None,
            },
        )
        .await
        {
            Response::Error { code, .. } => assert_eq!(code, "not_git_repository"),
            response => panic!("unexpected: {response:?}"),
        }
        client = host.client().await;
    }
    assert!(matches!(
        ask(
            &mut client,
            Request::ReadFile {
                project_id: project.id.clone(),
                path: "report.md".into(),
            }
        )
        .await,
        Response::Content { text, truncated: false } if text == "resource\n"
    ));
    // An incomplete .git directory remains an actionable failure.
    std::fs::create_dir(root.path().join(".git")).unwrap();
    match ask(
        &mut client,
        Request::GitReview {
            project_id: project.id.clone(),
            scope: GitReviewScope::Branch,
            base: None,
            repo_path: None,
            ack_rev: None,
        },
    )
    .await
    {
        Response::Error { code, .. } => assert_eq!(code, "request_failed"),
        response => panic!("unexpected: {response:?}"),
    }

    // Multi-repo non-Git umbrella directory exposes child repos and worktrees cleanly.
    let umbrella = tempfile::tempdir().unwrap();
    let child_repo = umbrella.path().join("continue");
    std::fs::create_dir_all(&child_repo).unwrap();
    let git = |cwd: &std::path::Path, args: &[&str]| {
        assert!(
            std::process::Command::new("git")
                .args(args)
                .current_dir(cwd)
                .status()
                .unwrap()
                .success()
        );
    };
    git(&child_repo, &["init", "-q", "-b", "main"]);
    git(&child_repo, &["config", "user.name", "Fixture"]);
    git(
        &child_repo,
        &["config", "user.email", "fixture@example.test"],
    );
    std::fs::write(child_repo.join("README.md"), "v1\n").unwrap();
    git(&child_repo, &["add", "."]);
    git(&child_repo, &["commit", "-qm", "init"]);
    let wt_dir = umbrella
        .path()
        .join(".oh-my-code/worktree/continue/feat-branch");
    std::fs::create_dir_all(wt_dir.parent().unwrap()).unwrap();
    git(
        &child_repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat/branch",
            wt_dir.to_str().unwrap(),
            "HEAD",
        ],
    );
    std::fs::write(wt_dir.join("README.md"), "v2\n").unwrap();
    git(&wt_dir, &["add", "."]);
    git(&wt_dir, &["commit", "-qm", "feat change"]);

    let Response::Project {
        project: umbrella_project,
    } = ask(
        &mut client,
        Request::AddProject {
            path: umbrella.path().to_string_lossy().into(),
            name: None,
        },
    )
    .await
    else {
        panic!("umbrella project")
    };
    let Response::GitRepositories {
        repositories,
        truncated: false,
    } = ask(
        &mut client,
        Request::GitRepositories {
            project_id: umbrella_project.id.clone(),
        },
    )
    .await
    else {
        panic!("expected git_repositories")
    };
    assert_eq!(repositories.len(), 2);
    assert_eq!(repositories[0].path, "continue");
    assert_eq!(
        repositories[1].path,
        ".oh-my-code/worktree/continue/feat-branch"
    );

    let wt_path = Some(".oh-my-code/worktree/continue/feat-branch".to_owned());
    let Response::GitInfo { info: wt_info } = ask(
        &mut client,
        Request::GitInfo {
            project_id: umbrella_project.id.clone(),
            repo_path: wt_path.clone(),
        },
    )
    .await
    else {
        panic!("expected child git_info")
    };
    assert_eq!(wt_info.branch.as_deref(), Some("feat/branch"));

    let Response::GitReview { review: wt_review } = ask(
        &mut client,
        Request::GitReview {
            project_id: umbrella_project.id.clone(),
            scope: GitReviewScope::Branch,
            base: Some("refs/heads/main".into()),
            repo_path: wt_path.clone(),
            ack_rev: None,
        },
    )
    .await
    else {
        panic!("expected child git_review")
    };
    assert_eq!((wt_review.added, wt_review.removed), (1, 1));
    assert!(matches!(
        ask(
            &mut client,
            Request::GitReviewDiff {
                project_id: umbrella_project.id,
                scope: GitReviewScope::Branch,
                base: wt_review.base,
                head: wt_review.head,
                path: "README.md".into(),
                full_context: false,
                repo_path: wt_path,
            },
        )
        .await,
        Response::Content { text, .. } if text.contains("+v2")
    ));
}

#[tokio::test]
async fn snapshot_pages_preserve_all_files_and_undo_after_reconnect() {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let id = session(&mut client, root.path()).await;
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
    assert!(matches!(
        send(&mut client, &id, "many-files", "task-edit-many").await,
        Response::Accepted { .. }
    ));
    let events = wait(&mut client, &id, Status::Completed).await;
    let saved = events
        .iter()
        .find_map(|e| {
            if let EventKind::TurnChanges { changes } = &e.event {
                Some(changes)
            } else {
                None
            }
        })
        .unwrap();
    assert_eq!(saved.summary.total_files, Some(131));
    assert_eq!(saved.summary.entries.len(), 64);
    assert!(!saved.summary.truncated);
    let mut reconnected = host.client().await;
    let mut offset = None;
    let mut names = Vec::new();
    loop {
        let Response::TurnChanges { changes } = ask(
            &mut reconnected,
            Request::TurnChangeSummary {
                session_id: id.clone(),
                request_id: "many-files".into(),
                offset,
                path: None,
            },
        )
        .await
        else {
            panic!()
        };
        assert!(changes.summary.entries.len() <= 64);
        names.extend(changes.summary.entries.iter().map(|e| e.path.clone()));
        match changes.summary.next_offset {
            Some(next) => {
                assert!(next > offset.unwrap_or(0));
                offset = Some(next)
            }
            None => break,
        }
    }
    assert_eq!(names.len(), 131);
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 131);
    let Response::TurnChanges { changes } = ask(
        &mut reconnected,
        Request::TurnChangeSummary {
            session_id: id.clone(),
            request_id: "many-files".into(),
            offset: None,
            path: Some("file-129.txt".into()),
        },
    )
    .await
    else {
        panic!()
    };
    assert!(
        changes
            .summary
            .entries
            .iter()
            .any(|entry| entry.path == "file-129.txt")
    );
    assert!(matches!(
        ask(
            &mut reconnected,
            Request::TurnChangeSummary {
                session_id: id.clone(),
                request_id: "many-files".into(),
                offset: Some(1000),
                path: None
            }
        )
        .await,
        Response::Error { .. }
    ));
    let Response::Content { text, .. } = ask(
        &mut reconnected,
        Request::TurnChangeDiff {
            session_id: id.clone(),
            request_id: "many-files".into(),
            path: "file-129.txt".into(),
        },
    )
    .await
    else {
        panic!()
    };
    assert!(text.contains("+new 129"));
    let Response::TurnChanges { changes } = ask(
        &mut reconnected,
        Request::UndoTurnChanges {
            session_id: id.clone(),
            request_id: "many-files".into(),
        },
    )
    .await
    else {
        panic!()
    };
    assert_eq!(changes.undo, latte_work_protocol::TurnUndoStatus::Reverted);
    for n in 0..130 {
        assert!(!root.path().join(format!("file-{n:03}.txt")).exists());
    }
    assert!(!root.path().join("task.txt").exists());
    let db = rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    let largest: i64 = db
        .query_row(
            "SELECT MAX(octet_length(data)) FROM turn_changes",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(largest < 256 * 1024);
}
#[tokio::test]
async fn snapshot_legacy_oversized_events_advance_cursor_and_leave_other_sessions_live() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let root = tempfile::tempdir().unwrap();
    let other_root = tempfile::tempdir().unwrap();
    let id = session(&mut client, root.path()).await;
    let other = session(&mut client, other_root.path()).await;
    let old = serde_json::json!({"kind":"notice","text":"x".repeat(3*1024*1024)}).to_string();
    let db = rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    db.execute(
        "INSERT INTO events(session_id,at,data) VALUES (?1,1,?2)",
        rusqlite::params![id, old],
    )
    .unwrap();
    let blocked = db.last_insert_rowid() as f64;
    drop(db);
    assert!(matches!(
        send(&mut client, &id, "after-oversized", "identity").await,
        Response::Accepted { .. }
    ));
    let events = wait(&mut client, &id, Status::Completed).await;
    assert!(events.iter().any(|e| e.seq == blocked
        && matches!(&e.event, EventKind::Notice { text } if text.len() < 96 * 1024)
        && e.content_size == Some(old.len())));
    // The full payload streams back in frame-safe chunks that reassemble exactly.
    let mut assembled = 0;
    let mut offset = 0;
    loop {
        let Response::EventContent {
            encoding,
            chunk,
            total,
            next,
        } = ask(
            &mut client,
            Request::EventContent {
                session_id: id.clone(),
                seq: blocked,
                offset,
            },
        )
        .await
        else {
            panic!("event content")
        };
        assert_eq!(encoding, latte_work_protocol::ContentEncoding::Text);
        assert_eq!(total, 3 * 1024 * 1024);
        assert!(chunk.len() <= 512 * 1024 + 8);
        assembled += chunk.len();
        match next {
            Some(next_offset) => {
                assert!(next_offset > offset);
                offset = next_offset;
            }
            None => break,
        }
    }
    assert_eq!(assembled, 3 * 1024 * 1024);
    assert!(matches!(
        ask(
            &mut client,
            Request::EventContent {
                session_id: id.clone(),
                seq: blocked,
                offset: 3 * 1024 * 1024 + 1,
            }
        )
        .await,
        Response::Error { .. }
    ));
    // A multibyte payload rejects offsets landing inside a character instead
    // of panicking with the shared database lock held; the other session keeps
    // serving polls afterwards.
    // Stop the completed producer before fixing the cursor: optional title
    // responses may otherwise append notices after the Completed snapshot.
    assert!(matches!(
        ask(
            &mut client,
            Request::CloseAgentSession {
                session_id: id.clone(),
                only_if_idle: None,
            }
        )
        .await,
        Response::Ok
    ));
    let Response::Events {
        events: settled, ..
    } = ask(
        &mut client,
        Request::Poll {
            session_id: id.clone(),
            after: 0.0,
        },
    )
    .await
    else {
        panic!("settled history")
    };
    let cursor = settled.last().unwrap().seq;
    let db = rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    db.execute(
        "INSERT INTO events(session_id,at,data) VALUES (?1,2,?2)",
        rusqlite::params![
            id,
            serde_json::json!({
                "kind":"tool_result",
                "id":"exec-cjk",
                "content":"中文负载".repeat(80_000),
                "is_error":false
            })
            .to_string()
        ],
    )
    .unwrap();
    let cjk = db.last_insert_rowid() as f64;
    drop(db);
    for offset in [1usize, 4, 5] {
        assert!(matches!(
            ask(
                &mut client,
                Request::EventContent {
                    session_id: id.clone(),
                    seq: cjk,
                    offset,
                }
            )
            .await,
            Response::Error { .. }
        ));
    }
    assert!(matches!(
        ask(
            &mut client,
            Request::EventContent {
                session_id: id.clone(),
                seq: cjk,
                offset: 0,
            }
        )
        .await,
        Response::EventContent {
            encoding: latte_work_protocol::ContentEncoding::Text,
            ..
        }
    ));
    assert!(events.iter().any(|e| matches!(
        e.event,
        EventKind::State {
            status: Status::Completed,
            ..
        }
    )));
    let Response::Events { events, .. } = ask(
        &mut client,
        Request::Poll {
            session_id: id,
            after: cursor,
        },
    )
    .await
    else {
        panic!()
    };
    // The follow-up poll delivers only the multibyte tool result inserted for
    // the offset probes.
    assert!(matches!(
        events.as_slice(),
        [event] if event.seq == cjk
    ));
    assert!(matches!(
        send(&mut client, &other, "other-session", "identity").await,
        Response::Accepted { .. }
    ));
    wait(&mut client, &other, Status::Completed).await;
}

#[tokio::test]
async fn skill_management_is_host_local_reversible_and_prompt_free() {
    use latte_work_protocol::{SkillScope, SkillState};
    let home = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let config = home.path().join(".claude");
    let host = Host::start_with_environment(&[
        ("HOME", home.path().as_os_str()),
        ("CLAUDE_CONFIG_DIR", config.as_os_str()),
    ])
    .await;
    let mut client = host.client().await;
    let system = home.path().join(".agents/skills/shared");
    let project_skill = root.path().join(".claude/skills/shared");
    for path in [&system, &project_skill] {
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(path.join("SKILL.md"), "---\nname: Shared\ndescription: Host-local installed skill\n---\n!`touch SHOULD_NOT_EXECUTE`\n").unwrap();
        std::fs::write(path.join("resource.txt"), "keep").unwrap();
    }
    let Response::Project { project } = ask(
        &mut client,
        Request::AddProject {
            path: root.path().to_string_lossy().into(),
            name: None,
        },
    )
    .await
    else {
        panic!("project")
    };
    let project_id = Some(project.id.clone());
    let Response::Skills {
        skills,
        warnings,
        truncated,
    } = ask(&mut client, Request::Skills { project_id: None }).await
    else {
        panic!("catalog")
    };
    assert!(warnings.is_empty());
    assert!(!truncated);
    assert_eq!(skills.len(), 3);
    assert_eq!(
        skills
            .iter()
            .filter(|s| s.scope == SkillScope::Platform)
            .count(),
        2
    );
    let system_id = skills
        .iter()
        .find(|s| s.scope == SkillScope::System)
        .unwrap()
        .id
        .clone();
    assert!(skills.iter().all(|s| s.scope != SkillScope::Project));
    // Legacy project requests must fail before resolving a project or touching its files.
    for request in [
        Request::Skills {
            project_id: project_id.clone(),
        },
        Request::SkillDetail {
            project_id: project_id.clone(),
            id: system_id.clone(),
        },
        Request::SetSkillState {
            project_id: project_id.clone(),
            id: system_id.clone(),
            state: SkillState::Disabled,
            expected_state: SkillState::Enabled,
        },
        Request::InstallSkill {
            project_id: project_id.clone(),
            scope: SkillScope::System,
            path: system.to_string_lossy().into(),
        },
        Request::InstallSkill {
            project_id: None,
            scope: SkillScope::Project,
            path: system.to_string_lossy().into(),
        },
    ] {
        let response = ask(&mut client, request).await;
        assert!(matches!(response, Response::Error { message, .. } if message.contains("全局")));
    }
    let mut expected_state = SkillState::Enabled;
    for state in [
        SkillState::Disabled,
        SkillState::Uninstalled,
        SkillState::Enabled,
    ] {
        let Response::Skills { skills, .. } = ask(
            &mut client,
            Request::SetSkillState {
                project_id: None,
                id: system_id.clone(),
                state,
                expected_state,
            },
        )
        .await
        else {
            panic!("state")
        };
        assert_eq!(
            skills.iter().find(|s| s.id == system_id).unwrap().state,
            state
        );
        expected_state = state;
        assert!(project_skill.join("SKILL.md").exists());
        let Response::SkillDetail { skill, markdown } = ask(
            &mut client,
            Request::SkillDetail {
                project_id: None,
                id: system_id.clone(),
            },
        )
        .await
        else {
            panic!("detail")
        };
        assert!(markdown.contains("SHOULD_NOT_EXECUTE"));
        assert_eq!(
            std::fs::read_to_string(Path::new(&skill.directory.unwrap()).join("resource.txt"))
                .unwrap(),
            "keep"
        );
    }
    assert!(matches!(
        ask(
            &mut client,
            Request::SetSkillState {
                project_id: None,
                id: "file:project-only".into(),
                state: SkillState::Disabled,
                expected_state: SkillState::Enabled,
            }
        )
        .await,
        Response::Error { .. }
    ));
    let builtin = skills
        .iter()
        .find(|s| s.scope == SkillScope::Platform)
        .unwrap();
    ask(
        &mut client,
        Request::SetSkillState {
            project_id: None,
            id: builtin.id.clone(),
            state: SkillState::Disabled,
            expected_state: SkillState::Enabled,
        },
    )
    .await;
    let mut reconnect = host.client().await;
    let Response::Skills { skills, .. } =
        ask(&mut reconnect, Request::Skills { project_id: None }).await
    else {
        panic!("reconnect")
    };
    assert_eq!(
        skills
            .iter()
            .find(|s| s.scope == SkillScope::Platform)
            .unwrap()
            .state,
        SkillState::Disabled
    );
    assert!(home.path().join(".agents/skills/shared/SKILL.md").exists());
    assert!(
        !home
            .path()
            .join(".agents/skills/latte-work-context")
            .exists()
    );
    assert!(!config.join("skills/latte-work-context").exists());
    assert!(!root.path().join("SHOULD_NOT_EXECUTE").exists());
    assert!(
        matches!(ask(&mut client, Request::Sessions { project_id: project.id }).await, Response::Sessions { sessions } if sessions.is_empty())
    );
    // A second server with the same HOME does not inherit Work's state-dir preference.
    let other = Host::start_with_environment(&[
        ("HOME", home.path().as_os_str()),
        ("CLAUDE_CONFIG_DIR", config.as_os_str()),
    ])
    .await;
    let mut other_client = other.client().await;
    let Response::Skills { skills, .. } =
        ask(&mut other_client, Request::Skills { project_id: None }).await
    else {
        panic!("other host")
    };
    assert_eq!(
        skills
            .iter()
            .find(|s| s.scope == SkillScope::Platform)
            .unwrap()
            .state,
        SkillState::Enabled
    );
}

#[tokio::test]
async fn skill_import_copies_full_packages_and_rejects_unsafe_content_without_prompts() {
    use latte_work_protocol::SkillScope;
    let home = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let packages = tempfile::tempdir().unwrap();
    let host = Host::start_with_environment(&[("HOME", home.path().as_os_str())]).await;
    let mut client = host.client().await;
    assert!(matches!(
        ask(&mut client, Request::Hello { version: VERSION }).await,
        Response::Hello {
            skill_management: true,
            ..
        }
    ));
    let Response::Project { project } = ask(
        &mut client,
        Request::AddProject {
            path: root.path().to_string_lossy().into(),
            name: None,
        },
    )
    .await
    else {
        panic!("project")
    };
    let source = packages.path().join("imported");
    std::fs::create_dir_all(source.join("scripts")).unwrap();
    std::fs::write(
        source.join("SKILL.md"),
        "---\nname: Imported\ndescription: Fixture\n---\n!`touch MUST_NOT_EXECUTE`\n",
    )
    .unwrap();
    std::fs::write(source.join("scripts/check.sh"), "touch MUST_NOT_EXECUTE").unwrap();
    let scope = SkillScope::System;
    let response = ask(
        &mut client,
        Request::InstallSkill {
            project_id: None,
            scope,
            path: source.to_string_lossy().into(),
        },
    )
    .await;
    let Response::Skills { skills, .. } = response else {
        panic!("{response:?}")
    };
    let installed = skills
        .iter()
        .find(|s| s.scope == scope && s.name == "Imported")
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(
            Path::new(installed.directory.as_ref().unwrap()).join("scripts/check.sh")
        )
        .unwrap(),
        "touch MUST_NOT_EXECUTE"
    );
    let unsafe_package = packages.path().join("unsafe-package");
    std::fs::create_dir(&unsafe_package).unwrap();
    std::fs::copy(source.join("SKILL.md"), unsafe_package.join("SKILL.md")).unwrap();
    std::os::unix::fs::symlink(source.join("SKILL.md"), unsafe_package.join("linked")).unwrap();
    assert!(matches!(
        ask(
            &mut client,
            Request::InstallSkill {
                project_id: None,
                scope: SkillScope::System,
                path: unsafe_package.to_string_lossy().into()
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(!home.path().join(".agents/skills/unsafe-package").exists());
    assert!(!root.path().join(".agents").exists());
    assert!(source.join("SKILL.md").exists());
    assert!(!root.path().join("MUST_NOT_EXECUTE").exists());
    assert!(
        matches!(ask(&mut client,Request::Sessions{project_id:project.id}).await,Response::Sessions{sessions}if sessions.is_empty())
    );
}
#[tokio::test]
async fn damaged_skill_preferences_do_not_block_agent_sessions_or_command_discovery() {
    for damage in ["json", "oversize", "symlink"] {
        let host = Host::start().await;
        let mut client = host.client().await;
        let root = tempfile::tempdir().unwrap();
        let prefs = host.directory.path().join("skills.json");
        match damage {
            "json" => std::fs::write(&prefs, "not-json").unwrap(),
            "oversize" => std::fs::write(&prefs, " ".repeat(64 * 1024 + 1)).unwrap(),
            _ => {
                let external = root.path().join("external.json");
                std::fs::write(&external, "{}").unwrap();
                std::os::unix::fs::symlink(external, &prefs).unwrap();
            }
        }
        let id = session(&mut client, root.path()).await;
        let Response::Session { session: current } = ask(
            &mut client,
            Request::Session {
                session_id: id.clone(),
            },
        )
        .await
        else {
            panic!("session")
        };
        for agent in ["claude", "traex"] {
            assert!(matches!(
                ask(
                    &mut client,
                    Request::AgentCommands {
                        project_id: current.project_id.clone(),
                        agent: agent.into(),
                        provider: None,
                    }
                )
                .await,
                Response::AgentCommands { .. }
            ));
            let id = if agent == "claude" {
                id.clone()
            } else {
                let Response::Session { session } = ask(
                    &mut client,
                    Request::CreateSession {
                        project_id: current.project_id.clone(),
                        agent: agent.into(),
                    },
                )
                .await
                else {
                    panic!("session")
                };
                session.id
            };
            let reply = send(&mut client, &id, &format!("damaged-prefs-{agent}"), "hello").await;
            assert!(
                matches!(reply, Response::Accepted { .. }),
                "{damage}/{agent}: {reply:?}"
            );
            wait(&mut client, &id, Status::Completed).await;
        }
        assert!(prefs.symlink_metadata().is_ok());
    }
}

#[tokio::test]
async fn skill_file_upload_installs_globally_and_rejects_foreign_attachment_paths() {
    use latte_work_protocol::SkillImportFile;
    let home = tempfile::tempdir().unwrap();
    let host = Host::start_with_environment(&[("HOME", home.path().as_os_str())]).await;
    let mut client = host.client().await;
    assert!(matches!(
        ask(&mut client, Request::Hello { version: VERSION }).await,
        Response::Hello {
            skill_file_import: true,
            ..
        }
    ));
    let mut files = Vec::new();
    for (path, body) in [
        ("SKILL.md", b"---\nname: upload-e2e\n---\nBody".as_slice()),
        ("references/note.txt", b"complete resource".as_slice()),
    ] {
        let Response::AttachmentUpload { id } = ask(
            &mut client,
            Request::BeginAttachment {
                name: path.rsplit('/').next().unwrap().into(),
                size: body.len() as u64,
            },
        )
        .await
        else {
            panic!("begin upload")
        };
        assert!(matches!(
            ask(
                &mut client,
                Request::AttachmentChunk {
                    id: id.clone(),
                    offset: 0,
                    data: body.to_vec()
                }
            )
            .await,
            Response::Ok
        ));
        let Response::FileReference { entry } =
            ask(&mut client, Request::FinishAttachment { id }).await
        else {
            panic!("complete upload")
        };
        files.push(SkillImportFile {
            path: path.into(),
            attachment: entry.path,
        });
    }
    let bad = SkillImportFile {
        path: "SKILL.md".into(),
        attachment: "/etc/passwd".into(),
    };
    assert!(matches!(
        ask(
            &mut client,
            Request::ImportSkillFiles {
                name: "foreign".into(),
                files: vec![bad]
            }
        )
        .await,
        Response::Error { .. }
    ));
    let Response::Skills { skills, .. } = ask(
        &mut client,
        Request::ImportSkillFiles {
            name: "upload-e2e".into(),
            files: files.clone(),
        },
    )
    .await
    else {
        panic!("global upload")
    };
    let entry = skills.iter().find(|s| s.name == "upload-e2e").unwrap();
    assert_eq!(entry.scope, latte_work_protocol::SkillScope::System);
    assert_eq!(
        std::fs::read(
            home.path()
                .join(".agents/skills/upload-e2e/references/note.txt")
        )
        .unwrap(),
        b"complete resource"
    );
    assert!(matches!(
        ask(
            &mut client,
            Request::ImportSkillFiles {
                name: "upload-e2e".into(),
                files
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(
        matches!(ask(&mut client, Request::RecentSessions { before: None }).await, Response::RecentSessions { sessions, .. } if sessions.is_empty())
    );
    assert!(!home.path().join(".claude/skills/upload-e2e").exists());
}

#[tokio::test]
async fn update_project_directory_closes_idle_sessions_blocks_active_turns_and_guards_task_baselines()
 {
    let host = Host::start().await;
    let mut c = host.client().await;
    let workspace = tempfile::tempdir().unwrap();
    let dir_a = workspace.path().join("alpha");
    let dir_b = workspace.path().join("beta");
    let dir_c = workspace.path().join("gamma");
    for path in [&dir_a, &dir_b, &dir_c] {
        std::fs::create_dir_all(path).unwrap();
    }
    let png_1x1: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, b'I', b'D', b'A', b'T', 0x78, 0x9c, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, b'I',
        b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82,
    ];
    std::fs::write(dir_a.join("task.txt"), "before in a\n").unwrap();
    std::fs::write(dir_a.join("icon.png"), png_1x1).unwrap();
    std::fs::write(dir_b.join("task.txt"), "secret in b\n").unwrap();
    std::fs::write(dir_b.join("icon.png"), png_1x1).unwrap();

    let sid = session(&mut c, &dir_a).await;
    let _other_sid = session(&mut c, &dir_c).await;
    let pid = match ask(&mut c, Request::Projects).await {
        Response::Projects { projects } => {
            projects
                .into_iter()
                .find(|p| p.path == dir_a.canonicalize().unwrap().to_string_lossy())
                .unwrap()
                .id
        }
        _ => unreachable!(),
    };

    // Capture a task baseline and a frozen turn in dir_a.
    send(&mut c, &sid, "turn-a", "task-edit").await;
    wait(&mut c, &sid, Status::Completed).await;

    // Open an idle session in dir_a so an actor is retained in memory.
    let idle_sid = match ask(
        &mut c,
        Request::CreateSession {
            project_id: pid.clone(),
            agent: "claude".into(),
        },
    )
    .await
    {
        Response::Session { session } => session.id,
        other => panic!("unexpected create session: {other:?}"),
    };
    assert!(matches!(
        ask(
            &mut c,
            Request::OpenAgentSession {
                session_id: idle_sid.clone(),
                provider: None,
            },
        )
        .await,
        Response::Ok
    ));

    // Active session must block directory updates without closing the idle session.
    send(&mut c, &sid, "running-turn", "hang").await;
    assert!(matches!(
        ask(
            &mut c,
            Request::UpdateProject {
                project_id: pid.clone(),
                name: "Moved".into(),
                path: dir_b.to_string_lossy().into_owned(),
            },
        )
        .await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut c,
            Request::ProjectAgentSessions {
                project_id: pid.clone(),
                after: None,
            },
        )
        .await,
        Response::ProjectAgentSessions { sessions, .. }
            if sessions.iter().any(|s| s.id == idle_sid && s.agent_session_open == Some(true))
    ));
    ask(
        &mut c,
        Request::Cancel {
            session_id: sid.clone(),
        },
    )
    .await;
    wait(&mut c, &sid, Status::Stopped).await;

    // Conflicting directory (dir_c) is rejected.
    assert!(matches!(
        ask(
            &mut c,
            Request::UpdateProject {
                project_id: pid.clone(),
                name: "Conflict".into(),
                path: dir_c.to_string_lossy().into_owned(),
            },
        )
        .await,
        Response::Error { .. }
    ));

    // A removed (hidden) project with historical sessions rejects directory reclamation with
    // an actionable hint, while an empty removed project is reclaimed cleanly (including its
    // exited terminals).
    let dir_hidden_hist = workspace.path().join("hidden-with-history");
    std::fs::create_dir_all(&dir_hidden_hist).unwrap();
    let _hidden_hist_sid = session(&mut c, &dir_hidden_hist).await;
    let hidden_hist_pid = match ask(&mut c, Request::Projects).await {
        Response::Projects { projects } => {
            projects
                .into_iter()
                .find(|p| p.path == dir_hidden_hist.canonicalize().unwrap().to_string_lossy())
                .unwrap()
                .id
        }
        _ => unreachable!(),
    };
    assert!(matches!(
        ask(
            &mut c,
            Request::RemoveProject {
                project_id: hidden_hist_pid,
            },
        )
        .await,
        Response::Projects { .. }
    ));
    assert!(matches!(
        ask(
            &mut c,
            Request::UpdateProject {
                project_id: pid.clone(),
                name: "Hidden History Conflict".into(),
                path: dir_hidden_hist.to_string_lossy().into_owned(),
            },
        )
        .await,
        Response::Error { message, .. }
            if message.contains("已移除的项目") && message.contains("历史会话")
    ));

    // Move project to dir_b: idle open session is closed and reported in closed_session_ids.
    let canonical_b = dir_b.canonicalize().unwrap().to_string_lossy().into_owned();
    let Response::ProjectUpdated {
        project,
        closed_session_ids,
        closed_terminal_ids,
    } = ask(
        &mut c,
        Request::UpdateProject {
            project_id: pid.clone(),
            name: "  Beta Project  ".into(),
            path: dir_b.to_string_lossy().into_owned(),
        },
    )
    .await
    else {
        panic!("expected ProjectUpdated");
    };
    assert!(closed_terminal_ids.is_empty());
    assert_eq!(project.id, pid);
    assert_eq!(project.name, "Beta Project");
    assert_eq!(project.path, canonical_b);
    assert!(closed_session_ids.contains(&idle_sid));
    assert!(matches!(
        ask(
            &mut c,
            Request::ProjectAgentSessions {
                project_id: pid.clone(),
                after: None,
            },
        )
        .await,
        Response::ProjectAgentSessions { sessions, .. } if sessions.is_empty()
    ));

    // Sending on idle_sid now spawns in dir_b rather than the old dir_a.
    send(&mut c, &idle_sid, "turn-b", "task-edit").await;
    wait(&mut c, &idle_sid, Status::Completed).await;
    assert_eq!(
        std::fs::read_to_string(dir_b.join("task.txt")).unwrap(),
        "agent change\nsecond line\n"
    );

    // Old session's task baseline diff & live task image preview reject the changed root,
    // while frozen turn diff remains readable.
    assert!(matches!(
        ask(
            &mut c,
            Request::TaskChangeDiff {
                session_id: sid.clone(),
                path: "task.txt".into(),
            },
        )
        .await,
        Response::Error { message, .. } if message.contains("项目目录已改变")
    ));
    assert!(matches!(
        ask(
            &mut c,
            Request::PreviewChange {
                target: latte_work_protocol::ChangePreviewTarget::Task {
                    session_id: sid.clone(),
                },
                path: "icon.png".into(),
                before: false,
                offset: 0,
            },
        )
        .await,
        Response::Error { message, .. } if message.contains("项目目录已改变")
    ));
    assert!(matches!(
        ask(
            &mut c,
            Request::TurnChangeDiff {
                session_id: sid.clone(),
                request_id: "turn-a".into(),
                path: "task.txt".into(),
            },
        )
        .await,
        Response::Content { text, .. } if text.contains("+agent change")
    ));
}

#[tokio::test]
async fn update_project_directory_guards_terminals_and_preserves_claude_resume_fork_and_offline_metadata()
 {
    let host = Host::start_with_environment(&[(
        "LATTE_FIXTURE_CHILD_NATIVE_FILE",
        std::ffi::OsStr::new("1"),
    )])
    .await;
    let mut c = host.client().await;
    let workspace = tempfile::tempdir().unwrap();
    let dir_a = workspace.path().join("claude-old");
    let dir_b = workspace.path().join("claude-new");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();

    let sid = session(&mut c, &dir_a).await;
    let pid = match ask(&mut c, Request::Projects).await {
        Response::Projects { projects } => {
            projects
                .into_iter()
                .find(|p| p.path == dir_a.canonicalize().unwrap().to_string_lossy())
                .unwrap()
                .id
        }
        _ => unreachable!(),
    };

    // Seed a saved Claude session with a native subagent transcript in dir_a, then close it.
    ask(
        &mut c,
        Request::Send {
            provider: Some(latte_work_protocol::TurnProvider::Cli),
            session_id: sid.clone(),
            request_id: "seed-subagent".into(),
            text: "subagent-process".into(),
            model: None,
            effort: None,
            permission_mode: None,
        },
    )
    .await;
    wait(&mut c, &sid, Status::Completed).await;
    let subagent_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match ask(
            &mut c,
            Request::CloseAgentSession {
                session_id: sid.clone(),
                only_if_idle: Some(true),
            },
        )
        .await
        {
            Response::Ok => break,
            Response::Error { message, .. } if message.contains("请确认后关闭") => {
                assert!(
                    Instant::now() < subagent_deadline,
                    "fixture did not become idle: {message}"
                );
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
            other => panic!("unexpected close response: {other:?}"),
        }
    }
    let Response::Subagents { tasks, .. } = ask(
        &mut c,
        Request::Subagents {
            session_id: sid.clone(),
            offset: None,
        },
    )
    .await
    else {
        panic!("subagents");
    };
    let child_task_id = tasks
        .iter()
        .find(|t| t.native_id == "process-native")
        .expect("native child task")
        .id
        .clone();
    // Drop SQLite stream rows so SubagentHistory exercises native JSONL fallback in former_paths.
    let database = rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    database
        .execute("DELETE FROM subagent_history WHERE session_id=?1", [&sid])
        .unwrap();
    database
        .execute(
            "DELETE FROM subagent_history_sources WHERE session_id=?1",
            [&sid],
        )
        .unwrap();
    drop(database);

    // Open a live terminal in dir_a and an idle agent session: UpdateProject must reject
    // the directory move while the terminal is running without closing the idle session.
    let idle_sid = match ask(
        &mut c,
        Request::CreateSession {
            project_id: pid.clone(),
            agent: "claude".into(),
        },
    )
    .await
    {
        Response::Session { session } => session.id,
        other => panic!("create idle session: {other:?}"),
    };
    assert!(matches!(
        ask(
            &mut c,
            Request::OpenAgentSession {
                session_id: idle_sid.clone(),
                provider: None,
            },
        )
        .await,
        Response::Ok
    ));
    let term_id = uuid::Uuid::new_v4().to_string();
    assert!(matches!(
        ask(
            &mut c,
            Request::CreateTerminal {
                project_id: pid.clone(),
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
    assert!(matches!(
        ask(
            &mut c,
            Request::UpdateProject {
                project_id: pid.clone(),
                name: "Blocked By Terminal".into(),
                path: dir_b.to_string_lossy().into_owned(),
            },
        )
        .await,
        Response::Error { message, .. } if message.contains("运行中的终端")
    ));
    assert!(matches!(
        ask(
            &mut c,
            Request::ProjectAgentSessions {
                project_id: pid.clone(),
                after: None,
            },
        )
        .await,
        Response::ProjectAgentSessions { sessions, .. }
            if sessions.iter().any(|s| s.id == idle_sid && s.agent_session_open == Some(true))
    ));

    // Let the shell exit naturally so an exited PTY entry remains in Host memory.
    terminal_write(&mut c, &term_id, b"exit\n").await;
    let exit_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Terminals { terminals } = ask(
            &mut c,
            Request::Terminals {
                project_id: pid.clone(),
            },
        )
        .await
        else {
            panic!("terminals");
        };
        if terminals.iter().any(|t| t.id == term_id && t.exited) {
            break;
        }
        assert!(Instant::now() < exit_deadline, "terminal did not exit");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Moving the project purges the exited terminal and closes the idle session cleanly.
    let Response::ProjectUpdated {
        closed_session_ids,
        closed_terminal_ids,
        ..
    } = ask(
        &mut c,
        Request::UpdateProject {
            project_id: pid.clone(),
            name: "Claude Moved".into(),
            path: dir_b.to_string_lossy().into_owned(),
        },
    )
    .await
    else {
        panic!("expected ProjectUpdated");
    };
    assert!(closed_session_ids.contains(&idle_sid));
    assert_eq!(closed_terminal_ids, vec![term_id]);
    assert!(matches!(
        ask(
            &mut c,
            Request::Terminals {
                project_id: pid.clone(),
            },
        )
        .await,
        Response::Terminals { terminals } if terminals.is_empty()
    ));

    // Remove the old directory from disk to simulate a real folder move/rename.
    std::fs::remove_dir_all(&dir_a).unwrap();

    // Offline rename & subagent native history still resolve via former_paths.
    assert!(matches!(
        ask(
            &mut c,
            Request::RenameSession {
                session_id: sid.clone(),
                title: "Renamed After Move".into(),
                provider: None,
            },
        )
        .await,
        Response::Session { session } if session.title == "Renamed After Move" && session.custom_title
    ));
    let Response::SubagentHistory { events, source, .. } = ask(
        &mut c,
        Request::SubagentHistory {
            session_id: sid.clone(),
            task_id: child_task_id,
            after: None,
            source: None,
            provider: Some(latte_work_protocol::TurnProvider::Cli),
        },
    )
    .await
    else {
        panic!("subagent history");
    };
    assert_eq!(source, "native");
    assert!(events.iter().any(
        |e| matches!(&e.event, EventKind::Text { text } if text.contains("text only in native file"))
    ));

    // Forking a brand-new side chat BEFORE resuming the parent session copies the parent's
    // native transcript into the new cwd bucket so `--fork-session` succeeds in dir_b.
    let Response::Session { session: side } = ask(
        &mut c,
        Request::OpenSideChat {
            session_id: sid.clone(),
            side_id: None,
        },
    )
    .await
    else {
        panic!("open side chat");
    };
    assert!(matches!(
        send(&mut c, &side.id, "side-after-move", "hello").await,
        Response::Accepted { .. }
    ));
    let side_events = wait(&mut c, &side.id, Status::Completed).await;
    assert!(
        side_events
            .iter()
            .any(|e| matches!(&e.event, EventKind::Text { text } if !text.is_empty())),
        "expected side chat text event, got: {side_events:?}"
    );
    let Response::Session {
        session: parent_after_move,
    } = ask(
        &mut c,
        Request::Session {
            session_id: sid.clone(),
        },
    )
    .await
    else {
        panic!("parent session");
    };
    let Response::Session {
        session: completed_side,
    } = ask(
        &mut c,
        Request::Session {
            session_id: side.id.clone(),
        },
    )
    .await
    else {
        panic!("completed side session");
    };
    assert!(completed_side.native_id.is_some());
    assert_ne!(completed_side.native_id, parent_after_move.native_id);

    // Resuming the main session also migrates and runs in dir_b.
    assert!(matches!(
        send(&mut c, &sid, "main-after-move", "task-edit").await,
        Response::Accepted { .. }
    ));
    wait(&mut c, &sid, Status::Completed).await;
    assert!(dir_b.join("task.txt").exists());
    assert!(matches!(
        ask(
            &mut c,
            Request::RenameSession {
                session_id: sid.clone(),
                title: "Updated In B".into(),
                provider: None,
            },
        )
        .await,
        Response::Session { session } if session.title == "Updated In B"
    ));

    // Round-trip `/A -> /B -> /A` (also reclaiming an empty removed project on recreated dir_a
    // with an exited terminal): moving back to dir_a must overwrite the stale transcript left in
    // dir_a's Claude bucket with the fresher dir_b transcript before resuming.
    std::fs::create_dir_all(&dir_a).unwrap();
    let Response::Project {
        project: temp_hidden,
    } = ask(
        &mut c,
        Request::AddProject {
            name: Some("Temp Hidden".into()),
            path: dir_a.to_string_lossy().into_owned(),
        },
    )
    .await
    else {
        panic!("create temp hidden project");
    };
    let hidden_term_id = uuid::Uuid::new_v4().to_string();
    assert!(matches!(
        ask(
            &mut c,
            Request::CreateTerminal {
                project_id: temp_hidden.id.clone(),
                terminal_id: hidden_term_id.clone(),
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
    terminal_write(&mut c, &hidden_term_id, b"exit\n").await;
    let hidden_exit_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Terminals { terminals } = ask(
            &mut c,
            Request::Terminals {
                project_id: temp_hidden.id.clone(),
            },
        )
        .await
        else {
            panic!("hidden terminals");
        };
        if terminals.iter().any(|t| t.id == hidden_term_id && t.exited) {
            break;
        }
        assert!(
            Instant::now() < hidden_exit_deadline,
            "hidden terminal did not exit"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(matches!(
        ask(
            &mut c,
            Request::RemoveProject {
                project_id: temp_hidden.id.clone(),
            },
        )
        .await,
        Response::Projects { .. }
    ));

    let canonical_a = dir_a.canonicalize().unwrap().to_string_lossy().into_owned();
    let Response::ProjectUpdated {
        project: returned_a,
        closed_session_ids: roundtrip_closed_sessions,
        closed_terminal_ids: roundtrip_closed_terminals,
    } = ask(
        &mut c,
        Request::UpdateProject {
            project_id: pid.clone(),
            name: "Claude Returned".into(),
            path: dir_a.to_string_lossy().into_owned(),
        },
    )
    .await
    else {
        panic!("expected ProjectUpdated back to dir_a");
    };
    assert_eq!(returned_a.path, canonical_a);
    assert!(roundtrip_closed_sessions.contains(&sid));
    assert_eq!(roundtrip_closed_terminals, vec![hidden_term_id]);

    let native_id = parent_after_move.native_id.expect("parent native_id");
    let escaped_a: String = canonical_a
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    let transcript_a = host
        .directory
        .path()
        .join("claude-config/projects")
        .join(escaped_a)
        .join(format!("{native_id}.jsonl"));

    // Forking a new side chat on the `/A -> /B -> /A` return leg before resuming the main session
    // refreshes the stale dir_a parent transcript from dir_b first.
    let Response::Session {
        session: roundtrip_side,
    } = ask(
        &mut c,
        Request::OpenSideChat {
            session_id: sid.clone(),
            side_id: Some(uuid::Uuid::new_v4().to_string()),
        },
    )
    .await
    else {
        panic!("open roundtrip side chat");
    };
    assert!(matches!(
        send(&mut c, &roundtrip_side.id, "side-roundtrip-a", "hello").await,
        Response::Accepted { .. }
    ));
    wait(&mut c, &roundtrip_side.id, Status::Completed).await;
    let refreshed_before_resume = std::fs::read_to_string(&transcript_a).unwrap();
    assert!(
        refreshed_before_resume.contains("Updated In B"),
        "expected side-chat fork on return leg to refresh stale dir_a transcript, got:\n{refreshed_before_resume}"
    );

    assert!(matches!(
        send(&mut c, &sid, "main-roundtrip-a", "task-edit").await,
        Response::Accepted { .. }
    ));
    wait(&mut c, &sid, Status::Completed).await;
    assert!(dir_a.join("task.txt").exists());
    let transcript_text = std::fs::read_to_string(&transcript_a).unwrap();
    assert!(
        transcript_text.contains("Updated In B"),
        "expected stale dir_a transcript to be overwritten with fresher dir_b history, got:\n{transcript_text}"
    );
}

#[tokio::test]
async fn default_state_dir_uses_latte_continue_data_under_home() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::Builder::new()
        .prefix("lw-home-")
        .tempdir_in("/tmp")
        .unwrap();
    let project_dir = home.path().join("my-local-repo");
    std::fs::create_dir_all(&project_dir).unwrap();

    let data_dir = home.path().join(".latte/continue/data");
    let mut server_proc = Command::new(env!("CARGO_BIN_EXE_latte-continue-server"))
        .arg("serve")
        .env("HOME", home.path())
        .env("LATTE_WORK_AGENT_ENV", "inherit")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !data_dir.join("control.sock").exists() {
        assert!(
            Instant::now() < deadline,
            "latte-continue-server readiness timeout"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    for dir in [home.path().join(".latte/continue"), data_dir.clone()] {
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    let bridge = fixture_bridge::prepare(
        &data_dir,
        &[("HOME", home.path().as_os_str())],
        Path::new(env!("CARGO_BIN_EXE_latte-continue-server")),
    );
    let mut client = Client::local(&bridge, Some(&data_dir)).await.unwrap();
    assert!(matches!(
        ask(
            &mut client,
            Request::AddProject {
                path: project_dir.to_string_lossy().into_owned(),
                name: Some("Clean Spec Project".into()),
            },
        )
        .await,
        Response::Project { .. }
    ));
    assert!(data_dir.join("state.sqlite").is_file());
    drop(client);
    let _ = server_proc.kill();
    let _ = server_proc.wait();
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
    let mut claude_row: latte_work_protocol::Session = serde_json::from_str(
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
    let mut opencode_row: latte_work_protocol::Session = serde_json::from_str(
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
        "LATTE_WORK_IDLE_SESSION_TTL_MS",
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

#[tokio::test]
async fn orphan_daemon_exits_when_control_socket_is_removed_while_idle() {
    let dir = tempfile::Builder::new()
        .prefix("lw-orphan-")
        .tempdir_in("/tmp")
        .unwrap();
    let env = [("LATTE_WORK_ORPHAN_CHECK_MS", std::ffi::OsStr::new("50"))];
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
                Ok(latte_work_client::TransportEvent::Disconnected(_)) | Err(_) => return,
                Ok(latte_work_client::TransportEvent::Server(_)) => {}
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

#[tokio::test]
async fn upgrade_closed_client_reconciles_an_unadmitted_request_without_replay() {
    use serde_json::json;
    let mut host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    let baseline = upgrade_poll_all(&mut client, &id).await;
    assert_eq!(baseline.0, Status::Ready);
    let files = upgrade_execution_files(&host, project.path());
    assert!(files.iter().all(Option::is_none));
    let old_server_id = client.server_id().to_owned();
    assert_eq!(
        lifecycle(
            host.directory.path(),
            json!({"method":"prepare_upgrade", "server_id":old_server_id})
        )
        .await["kind"],
        "upgrade_ready"
    );
    host.wait_for_successful_exit().await;
    // This ID has never been sent. A closed old client cannot admit it to a daemon.
    let error = client
        .request(Request::Send {
            permission_mode: None,
            provider: None,
            session_id: id.clone(),
            request_id: "upgrade-after-exit".into(),
            text: "approve".into(),
            model: None,
            effort: None,
        })
        .await
        .expect_err("the old daemon has successfully exited");
    assert_upgrade_closed_transport(&client, &error);
    reconcile_unadmitted_upgrade_send(
        &mut host,
        &id,
        &old_server_id,
        "upgrade-after-exit",
        &baseline,
    )
    .await;
    assert_eq!(upgrade_execution_files(&host, project.path()), files);
}
