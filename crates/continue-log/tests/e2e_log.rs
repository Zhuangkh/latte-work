//! Standalone `continue-log` E2E: verifies bounded rotation, secret redaction,
//! bootstrap error persistence, and real child-process stderr ring capture through
//! the public `continue_log` API.
use continue_log::{LogConfig, RotatingWriter, clip_utf8, redact_secrets, write_bootstrap_error};
use std::fs;
use tracing_core::Level;

#[test]
fn rotating_writer_enforces_byte_and_archive_bounds_and_redacts_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = LogConfig::new(dir.path(), "e2e.log");
    cfg.max_file_bytes = 256;
    cfg.max_files = 3;
    cfg.max_entry_bytes = 200;
    cfg.min_level = Level::DEBUG;
    let writer = RotatingWriter::open(cfg).unwrap();

    for i in 0..24 {
        let secret_line = redact_secrets(&format!(
            "iter={i} authorization=Bearer sk-secret-token-1234567890abcdef https://user:pass123@example.com/api\n"
        ));
        writer.write_line(secret_line.as_bytes(), true).unwrap();
    }
    writer.flush();

    let files: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert!(
        files.len() <= 3,
        "retained file count must stay <= max_files (3), got {}",
        files.len()
    );
    for path in files {
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("sk-secret-token-1234567890abcdef"));
        assert!(!text.contains("pass123"));
    }

    // UTF-8 clipping must never split a multi-byte character.
    let clipped = clip_utf8("你好世界继续测试", 7);
    assert!(clipped.len() <= 7);
    assert!(clipped.is_char_boundary(clipped.len()));
}

#[test]
fn bootstrap_error_persists_redacted_diagnostics_in_state_dir() {
    let state_dir = tempfile::tempdir().unwrap();
    write_bootstrap_error(
        state_dir.path(),
        "startup failed with api_key=sk-ant-topsecret1234567890",
    );
    let bootstrap = state_dir.path().join("logs/bootstrap.log");
    let content = fs::read_to_string(&bootstrap).expect("bootstrap log created");
    assert!(content.contains("startup failed"));
    assert!(!content.contains("sk-ant-topsecret1234567890"));
}

#[cfg(unix)]
#[tokio::test]
async fn stderr_tail_captures_bounded_redacted_child_output() {
    let mut child = tokio::process::Command::new("/bin/sh")
        .args([
            "-c",
            "printf 'token=sk-live-secret999999999999\\nfinal-marker-ok\\n' >&2",
        ])
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let tail = continue_log::StderrTail::spawn(stderr, continue_log::DEFAULT_STDERR_RING_BYTES);
    let status = child.wait().await.unwrap();
    assert!(status.success());
    // Allow reader task to observe EOF.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let snapshot = tail.snapshot_redacted();
    assert!(snapshot.contains("final-marker-ok"), "got: {snapshot}");
    assert!(!snapshot.contains("sk-live-secret999999999999"));
}
