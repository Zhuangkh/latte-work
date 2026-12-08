//! Real-sidecar native desktop E2E: exercises the prepared `latte-continue-server` sidecar binary
//! through `continue-desktop`'s `Client::local` (`connect-local`), `Channels`, owner-bound
//! `lifecycle::close_resource`, and idle drain (`shutdown_if_idle`).
//!
//! Run after `make prepare` (included automatically in `make test-native`).
#![cfg(unix)]
use continue_client::Client;
use continue_desktop::{
    Connections, lifecycle,
    request_channels::{Channels, lane},
};
use continue_protocol::{Request, Response, VERSION, lifecycle::Resource};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Mutex;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);
impl TempDir {
    fn new(prefix: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        // Keep paths short under /tmp so macOS Unix sockets stay below 104 bytes.
        let path = PathBuf::from(format!("/tmp/{prefix}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn prepared_sidecar_binary() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("binaries");
    let entry = std::fs::read_dir(&dir)
        .expect("read apps/desktop/src-tauri/binaries; run `make prepare` first")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("latte-continue-server-"))
        })
        .expect("prepared latte-continue-server sidecar not found; run `make prepare` first");
    let head = std::fs::read(&entry).expect("read sidecar header");
    assert!(
        !head.starts_with(b"#!/"),
        "sidecar at {} is a stub; run `make prepare` before `e2e_sidecar`",
        entry.display()
    );
    entry
}

#[tokio::test]
async fn prepared_sidecar_connect_local_claims_vetoes_drain_closes_and_shuts_down_cleanly() {
    let sidecar = prepared_sidecar_binary();
    let state_dir = TempDir::new("cs-s");
    let project_dir = TempDir::new("cs-p");

    // `Client::local` uses `connect-local`, auto-starting the prepared sidecar daemon on demand.
    let mut primary = Client::local(&sidecar, Some(state_dir.path()))
        .await
        .expect("connect-local against prepared sidecar");
    let hello = primary
        .request(Request::Hello {
            version: VERSION,
            timeout_profile: None,
        })
        .await
        .expect("hello handshake");
    let server_id = match hello {
        Response::Hello {
            version,
            server_id,
            skill_management,
            change_preview,
            ..
        } => {
            assert_eq!(version, VERSION);
            assert!(!server_id.is_empty());
            assert!(skill_management);
            assert!(change_preview);
            server_id
        }
        other => panic!("unexpected hello response: {other:?}"),
    };

    // Register a project and open a live PTY terminal through desktop Channels.
    let project_id = match primary
        .request(Request::AddProject {
            name: Some("sidecar-demo".into()),
            path: project_dir.path().to_string_lossy().into_owned(),
        })
        .await
        .expect("add project")
    {
        Response::Project { project } => project.id,
        other => panic!("unexpected add_project response: {other:?}"),
    };

    let primary = Arc::new(Mutex::new(primary));
    let channels = Channels::new(primary.clone());
    let state = Connections::default();
    state
        .clients
        .lock()
        .await
        .insert("local".into(), primary.clone());

    let terminal_id = uuid::Uuid::new_v4().to_string();
    let create_req = Request::CreateTerminal {
        project_id: project_id.clone(),
        terminal_id: terminal_id.clone(),
        cols: 80,
        rows: 24,
        session_id: None,
        repo_path: None,
        cwd: None,
    };
    let read_client = channels
        .client(lane(&create_req), || async {
            Err::<Client, String>("Read lane reuses primary".into())
        })
        .await
        .unwrap();
    read_client
        .lock()
        .await
        .claim_resources(
            state.owner_id().to_owned(),
            vec![Resource::Terminal(terminal_id.clone())],
        )
        .await
        .expect("claim owned terminal");
    state.owned_instances.lock().await.insert(
        ("local".into(), Resource::Terminal(terminal_id.clone())),
        server_id.clone(),
    );
    assert!(matches!(
        read_client
            .lock()
            .await
            .request(create_req)
            .await
            .expect("create terminal"),
        Response::Terminal { .. }
    ));

    // A live open terminal must veto idle daemon drain (`prepare_upgrade`).
    let mut probe = Client::local_cleanup(&sidecar, Some(state_dir.path()))
        .await
        .expect("open cleanup probe");
    assert_eq!(probe.server_id(), server_id);
    assert!(
        !probe
            .shutdown_if_idle()
            .await
            .expect("shutdown_if_idle while busy"),
        "open terminal must veto idle daemon drain"
    );
    drop(probe);

    // Owner-bound desktop lifecycle close releases the terminal on the real sidecar daemon.
    let sidecar_for_close = sidecar.clone();
    let state_path_for_close = state_dir.path().to_path_buf();
    lifecycle::close_resource(
        &state,
        "local",
        Request::CloseTerminal {
            terminal_id: terminal_id.clone(),
        },
        &|_host| {
            let bin = sidecar_for_close.clone();
            let dir = state_path_for_close.clone();
            async move {
                Client::local_cleanup(&bin, Some(&dir))
                    .await
                    .map_err(|e| e.to_string())
            }
        },
    )
    .await
    .expect("close owned terminal via desktop lifecycle boundary");

    assert!(matches!(
        read_client
            .lock()
            .await
            .request(Request::Terminals { project_id })
            .await
            .expect("list terminals after close"),
        Response::Terminals { terminals } if terminals.is_empty()
    ));

    // Once all resources are closed and other bridges drop, idle drain shuts the sidecar down.
    drop(read_client);
    drop(channels);
    state.clients.lock().await.clear();
    drop(primary);
    tokio::time::sleep(Duration::from_millis(50)).await;

    let mut drain = Client::local_cleanup(&sidecar, Some(state_dir.path()))
        .await
        .expect("open final drain client");
    assert!(
        drain
            .shutdown_if_idle()
            .await
            .expect("idle sidecar daemon must accept shutdown"),
        "idle sidecar daemon should drain cleanly once all owned resources are closed"
    );
}
