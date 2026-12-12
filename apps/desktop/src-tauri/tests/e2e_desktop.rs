//! Standalone `continue-desktop` E2E: compiled askpass helper, multi-lane IPC bridges,
//! owner-fenced cleanup reconnect, and WebView secret-redaction boundary.
#![cfg(unix)]
use continue_client::Client;
use continue_desktop::{
    Askpass, Connections, lifecycle,
    request_channels::{Channels, lane},
    ui_response,
};
use continue_protocol::{Request, Response, lifecycle::Resource};
use std::{
    os::unix::fs::PermissionsExt,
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
    fn new() -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let p =
            std::env::temp_dir().join(format!("continue-desktop-e2e-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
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

fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    path
}

#[tokio::test]
async fn askpass_submode_in_final_desktop_binary_reads_private_socket_and_cleans_up() {
    let binary = env!("CARGO_BIN_EXE_continue");
    let askpass = Askpass::start("ssh-ephemeral-secret-99".into()).unwrap();
    let socket = askpass.target().to_path_buf();
    assert!(socket.exists());

    let output = tokio::process::Command::new(binary)
        .env("CONTINUE_SSH_ASKPASS", "1")
        .env("CONTINUE_SSH_ASKPASS_SOCKET", &socket)
        .output()
        .await
        .expect("spawn desktop binary in askpass mode");
    assert!(output.status.success());
    assert_eq!(output.stdout, b"ssh-ephemeral-secret-99");

    drop(askpass);
    assert!(!socket.exists(), "askpass socket must be unlinked on drop");

    let missing = tokio::process::Command::new(binary)
        .env("CONTINUE_SSH_ASKPASS", "1")
        .env("CONTINUE_SSH_ASKPASS_SOCKET", &socket)
        .output()
        .await
        .expect("spawn desktop binary with closed socket");
    assert!(!missing.status.success());
}

#[tokio::test]
async fn multi_lane_host_channels_keep_ui_reads_responsive_during_slow_control_requests() {
    let dir = TempDir::new();
    let entered = dir.path().join("send-entered");
    let release = dir.path().join("send-release");
    let bridge = write_script(
        dir.path(),
        "lane-bridge",
        &format!(
            r#"#!/usr/bin/env python3
import json, pathlib, sys, time

entered = pathlib.Path({:?})
release = pathlib.Path({:?})

for raw in sys.stdin:
    req = json.loads(raw)
    method = req.get("method")
    if method == "hello":
        out = {{"kind": "hello", "version": 1, "server_id": "srv-lanes", "agents": []}}
    elif method == "send":
        entered.write_text("in-send")
        deadline = time.monotonic() + 10.0
        while not release.exists() and time.monotonic() < deadline:
            time.sleep(0.01)
        out = {{"kind": "accepted", "duplicate": False}}
    elif method == "projects":
        out = {{"kind": "projects", "projects": [{{"id": "p1", "name": "Demo", "path": "/tmp/demo"}}]}}
    elif method == "models":
        out = {{
            "kind": "models",
            "models": ["claude-sonnet-4-5"],
            "provider": None,
            "default_model": "claude-sonnet-4-5",
            "effort_levels": [],
            "model_labels": {{}},
        }}
    else:
        raise AssertionError(f"unexpected method: {{method}}")
    print(json.dumps(out), flush=True)
"#,
            entered.to_str().unwrap(),
            release.to_str().unwrap(),
        ),
    );

    let dir_path = dir.path().to_path_buf();
    let primary = Client::local_cleanup(&bridge, Some(&dir_path))
        .await
        .unwrap();
    let channels = Arc::new(Channels::new(Arc::new(Mutex::new(primary))));

    let send_req = Request::Send {
        session_id: "s1".into(),
        request_id: "r-slow".into(),
        text: "build".into(),
        provider: None,
        model: None,
        effort: None,
        permission_mode: None,
    };
    let read_req = Request::Projects;
    let meta_req = Request::Models {
        agent: "claude".into(),
        model: None,
        project_id: None,
        provider_selection: None,
    };

    let ch_control = channels.clone();
    let bridge_control = bridge.clone();
    let dp_control = dir_path.clone();
    let control_task = tokio::spawn(async move {
        let client = ch_control
            .client(lane(&send_req), || async {
                Client::local_cleanup(&bridge_control, Some(&dp_control)).await
            })
            .await
            .unwrap();
        let resp = client.lock().await.request(send_req).await.unwrap();
        assert!(matches!(resp, Response::Accepted { duplicate: false }));
        client
    });

    // Wait until the Control lane holds its client mutex and is blocked inside the `send` RPC.
    tokio::time::timeout(Duration::from_secs(5), async {
        while !entered.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("Control lane must enter its blocking RPC");

    // Timeouts must enclose BOTH mutex acquisition and RPC execution so shared-lock stalls fail.
    let read_client = tokio::time::timeout(
        Duration::from_millis(200),
        channels.client(lane(&read_req), || async {
            Err::<Client, String>("Read lane must reuse primary connection".into())
        }),
    )
    .await
    .expect("Read lane lookup must not stall behind Control lane")
    .unwrap();
    let projects = tokio::time::timeout(Duration::from_millis(200), async {
        read_client.lock().await.request(read_req).await
    })
    .await
    .expect("Read lane must acquire its lock and finish without stalling behind Control lane")
    .unwrap();
    assert!(matches!(projects, Response::Projects { projects } if projects.len() == 1));

    let meta_client = channels
        .client(lane(&meta_req), || async {
            Client::local_cleanup(&bridge, Some(&dir_path)).await
        })
        .await
        .unwrap();
    let models = tokio::time::timeout(Duration::from_millis(200), async {
        meta_client.lock().await.request(meta_req).await
    })
    .await
    .expect("Metadata lane must acquire its lock and finish without stalling behind Control lane")
    .unwrap();
    assert!(matches!(models, Response::Models { .. }));
    assert!(
        !control_task.is_finished(),
        "Control lane must still be blocked while Read and Metadata complete"
    );

    std::fs::write(&release, "go").unwrap();
    let control_client = control_task.await.unwrap();
    assert!(!Arc::ptr_eq(&read_client, &control_client));
    assert!(!Arc::ptr_eq(&meta_client, &control_client));
    assert!(!Arc::ptr_eq(&read_client, &meta_client));
}

#[tokio::test]
async fn owner_bound_close_recovers_over_fresh_bridge_and_blocks_provider_snapshots_from_webview() {
    let dir = TempDir::new();
    let state_file = dir.path().join("attempts.txt");
    let bridge = write_script(
        dir.path(),
        "close-bridge",
        &format!(
            r#"#!/usr/bin/env python3
import json, pathlib, sys

marker = pathlib.Path({:?})
count = int(marker.read_text()) if marker.exists() else 0
marker.write_text(str(count + 1))

for raw in sys.stdin:
    req = json.loads(raw)
    if req.get("method") == "hello":
        print(json.dumps({{"kind": "hello", "version": 1, "server_id": "srv-quit", "agents": []}}), flush=True)
    elif req.get("method") == "close_owned_resources":
        if count == 0:
            # First bridge drops mid-close; desktop must retry idempotently on a fresh bridge.
            sys.exit(1)
        assert req["server_id"] == "srv-quit"
        assert req["resources"] == [{{"kind": "terminal", "id": "term-42"}}]
        print(json.dumps({{"kind": "resources_closed"}}), flush=True)
"#,
            state_file.to_str().unwrap()
        ),
    );

    let state = Connections::default();
    let first = Client::local_cleanup(&bridge, Some(dir.path()))
        .await
        .unwrap();
    state
        .clients
        .lock()
        .await
        .insert("remote".into(), Arc::new(Mutex::new(first)));
    state.owned_instances.lock().await.insert(
        ("remote".into(), Resource::Terminal("term-42".into())),
        "srv-quit".into(),
    );

    let dir_path = dir.path().to_path_buf();
    lifecycle::close_resource(
        &state,
        "remote",
        Request::CloseTerminal {
            terminal_id: "term-42".into(),
        },
        &|_host| {
            let bridge = bridge.clone();
            let dir_path = dir_path.clone();
            async move {
                Client::local_cleanup(&bridge, Some(&dir_path))
                    .await
                    .map_err(|e| e.to_string())
            }
        },
    )
    .await
    .expect("idempotent close succeeds via fresh bridge");

    // Non-close requests are strictly rejected by the cleanup boundary.
    let rejected = lifecycle::close_resource(&state, "remote", Request::Projects, &|_| async {
        Err("unused".into())
    })
    .await;
    assert!(rejected.is_err());

    // WebView boundary refuses ProviderSnapshot payloads without leaking secrets.
    let snapshot: Response = serde_json::from_value(serde_json::json!({
        "kind": "provider_snapshot",
        "snapshot": {
            "provider": {
                "id": "p1",
                "name": "Private",
                "protocol": "anthropic_messages",
                "base_url": "https://api.example.test",
                "model": "claude-sonnet",
                "auth": "bearer",
                "has_credential": true
            },
            "credential": "never-expose-to-webview"
        }
    }))
    .unwrap();
    let err = ui_response(snapshot).unwrap_err();
    assert!(!err.contains("never-expose-to-webview"));
}
