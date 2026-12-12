//! Shared server E2E test harness and deterministic CLI fixture helpers.
#![allow(dead_code, unused_imports)]
pub mod fixture_bridge;
pub use continue_client::Client;
pub use continue_protocol::{EventKind, Request, Response, Status, VERSION};
pub use latte_work_platform::ipc::{self, Endpoint};
pub use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
pub use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
pub struct Host {
    pub directory: tempfile::TempDir,
    pub process: Child,
}

pub fn private_state_directory(prefix: &str) -> tempfile::TempDir {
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
    pub async fn start() -> Self {
        Self::start_with_environment(&[]).await
    }
    pub async fn start_with_environment(env: &[(&str, &std::ffi::OsStr)]) -> Self {
        let directory = private_state_directory("ct-");
        fixture_bridge::prepare(
            directory.path(),
            env,
            Path::new(env!("CARGO_BIN_EXE_latte-continue-server")),
        );
        let process = Self::spawn(directory.path(), env);
        let host = Self { directory, process };
        host.wait_ready().await;
        host
    }
    pub fn spawn(directory: &Path, env: &[(&str, &std::ffi::OsStr)]) -> Child {
        Self::spawn_with_removed_environment(directory, env, &[])
    }
    pub fn spawn_with_removed_environment(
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
    pub fn spawn_binary(
        binary: &Path,
        directory: &Path,
        env: &[(&str, &std::ffi::OsStr)],
        removed: &[&str],
    ) -> Child {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude.py");
        let mut command = Command::new(binary);
        command
            .env("CONTINUE_AGENT_ENV", "inherit")
            .arg("serve")
            .arg("--state-dir")
            .arg(directory)
            .env("CONTINUE_CLAUDE", fixture)
            .env(
                "CONTINUE_TRAEX",
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/traex.py"),
            )
            .env(
                "CONTINUE_CODEX",
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/codex.py"),
            )
            .env(
                "CONTINUE_OPENCODE",
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/opencode.py"),
            )
            .env(
                "CONTINUE_CURSOR",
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
    pub async fn wait_ready(&self) {
        wait_ready(self.directory.path(), Duration::from_secs(10)).await;
    }
    pub async fn client(&self) -> Client {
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
pub async fn wait_ready(path: &Path, timeout: Duration) {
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
                let reply = String::from_utf8(bytes)
                    .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
                let response: Response = serde_json::from_str(&reply)
                    .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
                assert!(matches!(response, Response::Hello { .. }), "{response:?}");
                Ok::<(), std::io::Error>(())
            };
            if attempt.await.is_ok() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("server readiness timeout");
}

pub async fn ask(c: &mut Client, r: Request) -> Response {
    c.request(r).await.unwrap()
}

pub async fn session(c: &mut Client, path: &Path) -> String {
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
            provider_selection: None,
            provider_name: None,
        },
    )
    .await
    {
        Response::Session { session } => session.id,
        r => panic!("{r:?}"),
    }
}

pub async fn wait(c: &mut Client, id: &str, status: Status) -> Vec<continue_protocol::Event> {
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

pub fn permission(events: &[continue_protocol::Event]) -> String {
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

pub async fn send(c: &mut Client, id: &str, request: &str, text: &str) -> Response {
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

pub async fn terminal_project(client: &mut Client, path: &Path) -> String {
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

pub async fn terminal_write(client: &mut Client, id: &str, data: &[u8]) {
    assert!(matches!(
        ask(
            client,
            Request::WriteTerminal {
                terminal_id: id.into(),
                data: data.to_vec(),
                only_if_idle: None,
            }
        )
        .await,
        Response::Ok
    ));
}

pub async fn terminal_until(
    client: &mut Client,
    id: &str,
    cursor: &mut f64,
    needle: &str,
) -> String {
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

pub fn process_is_running(pid: Pid) -> bool {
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

pub async fn lifecycle(path: &Path, request: serde_json::Value) -> serde_json::Value {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut stream = tokio::net::UnixStream::connect(path.join("control.sock"))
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

pub async fn assert_usage_replayed_after_title_notice(
    host: &Host,
    project: &Path,
    id: &str,
    events: &[continue_protocol::Event],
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

pub fn isolated_python_bin(root: &Path) -> PathBuf {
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

pub fn agent_pid(project: &Path) -> i32 {
    std::fs::read_to_string(project.join("fixture-agent-pid"))
        .unwrap()
        .parse()
        .unwrap()
}

pub async fn assert_gone(pid: i32) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while kill(Pid::from_raw(pid), None).is_ok() {
        assert!(
            Instant::now() < deadline,
            "owned process {pid} survived close"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub async fn queue_send(c: &mut Client, id: &str, request: &str, text: &str) -> Response {
    ask(
        c,
        Request::SendQueued {
            session_id: id.into(),
            request_id: request.into(),
            text: text.into(),
            model: None,
            effort: None,
            permission_mode: None,
            provider: Some(continue_protocol::TurnProvider::Cli),
        },
    )
    .await
}

pub async fn queue_until(c: &mut Client, id: &str, count: usize) -> Vec<continue_protocol::Event> {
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

pub async fn native_queue_ready(c: &mut Client, id: &str) {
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

pub async fn dispatch_queue(
    c: &mut Client,
    id: &str,
    request_id: &str,
    interrupt: bool,
) -> Response {
    ask(
        c,
        Request::DispatchQueuedMessage {
            session_id: id.into(),
            request_id: request_id.into(),
            revision: 0,
            interrupt,
            provider: Some(continue_protocol::TurnProvider::Cli),
        },
    )
    .await
}
