//! Workspace files, git review, task changes, and side-chat E2E tests.
#![cfg(unix)]
mod common;
use common::*;
#[path = "support/side_chat.rs"]
mod side_chat_e2e;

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
        matches!(ask(&mut c, Request::ChangeDiff { project_id: id.clone(), path: "hello.txt".into(), section: continue_protocol::ChangeSection::Staged }).await, Response::Content { text, truncated: false } if text.contains("+staged") && !text.contains("+working"))
    );
    assert!(matches!(
        ask(
            &mut c,
            Request::ChangeDiff {
                project_id: id.clone(),
                path: "../outside".into(),
                section: continue_protocol::ChangeSection::Untracked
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
async fn image_outputs_and_frozen_previews_survive_bridge_reconnect_without_live_fallback() {
    use continue_protocol::ChangePreviewTarget;
    let host = Host::start().await;
    let mut client = host.client().await;
    assert!(matches!(
        ask(
            &mut client,
            Request::Hello {
                version: VERSION,
                timeout_profile: None
            }
        )
        .await,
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
    assert_eq!(changes.undo, continue_protocol::TurnUndoStatus::Reverted);
    assert_eq!(
        std::fs::read_to_string(root.join("task.txt")).unwrap(),
        "agent change\nsecond line\n"
    );
}

#[tokio::test]
async fn turn_changes_freeze_each_request_and_undo_rejects_conflicts_then_reconciles_once() {
    use continue_protocol::TurnUndoStatus;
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
    use continue_protocol::GitReviewScope;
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

#[tokio::test]
async fn non_git_summary_error_is_typed_without_disabling_project_reads() {
    use continue_protocol::GitReviewScope;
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
    assert_eq!(changes.undo, continue_protocol::TurnUndoStatus::Reverted);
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
        assert_eq!(encoding, continue_protocol::ContentEncoding::Text);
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
            encoding: continue_protocol::ContentEncoding::Text,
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
async fn unreadable_workspace_file_completes_turn_with_unavailable_snapshot_instead_of_stopping() {
    use std::os::unix::fs::PermissionsExt;
    if nix::unistd::geteuid().is_root() {
        return;
    }
    let host =
        Host::start_with_environment(&[("CONTINUE_SNAPSHOT_WORKERS", std::ffi::OsStr::new("4"))])
            .await;
    let project = tempfile::tempdir().unwrap();
    for i in 0..8usize {
        std::fs::write(project.path().join(format!("readable_{i}.txt")), "ok\n").unwrap();
    }
    let unreadable = project.path().join("zz_unreadable.txt");
    std::fs::write(&unreadable, "secret\n").unwrap();
    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();

    // Run multiple turns across fresh sessions under 4 parallel workers without sending Cancel:
    // sibling cancellation inside the snapshot pool must never masquerade as user Stop.
    let mut client = host.client().await;
    for attempt in 0..4usize {
        let id = session(&mut client, project.path()).await;
        assert!(matches!(
            send(&mut client, &id, &format!("unreadable-{attempt}"), "hello").await,
            Response::Accepted { .. }
        ));
        let events = wait(&mut client, &id, Status::Completed).await;
        assert!(
            !events.iter().any(|e| matches!(
                e.event,
                EventKind::State {
                    status: Status::Stopped,
                    ..
                }
            )),
            "unreadable file must never trigger Stopped"
        );
        let Response::MessageQueue { paused, .. } = ask(
            &mut client,
            Request::MessageQueue {
                session_id: id.clone(),
            },
        )
        .await
        else {
            panic!("message queue response")
        };
        assert!(!paused, "unreadable snapshot failure must not pause queue");
        let Response::Session { session: sess } = ask(
            &mut client,
            Request::Session {
                session_id: id.clone(),
            },
        )
        .await
        else {
            panic!("session response")
        };
        let Response::ChangeSummary { summary } = ask(
            &mut client,
            Request::ChangeSummary {
                project_id: sess.project_id,
                session_id: Some(id),
                path: None,
                offset: None,
                ack_rev: None,
            },
        )
        .await
        else {
            panic!("change summary response")
        };
        assert!(
            summary.unavailable.is_some(),
            "snapshot error should be recorded as unavailable"
        );
    }

    let _ = std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o600));
}

#[tokio::test]
async fn pre_launch_cancel_on_first_turn_allows_second_turn_to_establish_task_baseline() {
    use std::os::unix::fs::PermissionsExt;
    let project = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let real_git =
        String::from_utf8(Command::new("which").arg("git").output().unwrap().stdout).unwrap();
    let real_git = real_git.trim();
    let gate_dir = tempfile::tempdir().unwrap();
    let entered_marker = gate_dir.path().join("entered");
    let done_marker = gate_dir.path().join("done");
    let git_wrapper = bin_dir.path().join("git");
    std::fs::write(
        &git_wrapper,
        format!(
            "#!/bin/sh\nif [ ! -f \"{done}\" ]; then\n  touch \"{entered}\"\n  touch \"{done}\"\n  sleep 2\nfi\nexec \"{real_git}\" \"$@\"\n",
            done = done_marker.display(),
            entered = entered_marker.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&git_wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path_env = format!(
        "{}:{}",
        bin_dir.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let host = Host::start_with_environment(&[("PATH", std::ffi::OsStr::new(&path_env))]).await;
    std::fs::write(project.path().join("task.txt"), "before\n").unwrap();

    let mut client = host.client().await;
    let id = session(&mut client, project.path()).await;

    // Turn 1: send a prompt and cancel while the pre-launch snapshot inventory is still running.
    assert!(matches!(
        send(&mut client, &id, "pre-cancel-turn-1", "task-edit").await,
        Response::Accepted { .. }
    ));
    let marker_deadline = Instant::now() + Duration::from_secs(5);
    while !entered_marker.exists() {
        assert!(
            Instant::now() < marker_deadline,
            "pre-launch snapshot never entered git inventory"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(matches!(
        ask(
            &mut client,
            Request::Cancel {
                session_id: id.clone(),
            },
        )
        .await,
        Response::Ok
    ));
    wait(&mut client, &id, Status::Stopped).await;
    assert_eq!(
        std::fs::read_to_string(project.path().join("task.txt")).unwrap(),
        "before\n",
        "pre-launch cancel must abort before launching the Agent"
    );

    // Turn 2: now execute normally; it must establish the session's task-level baseline.
    assert!(matches!(
        send(&mut client, &id, "real-turn-2", "task-edit").await,
        Response::Accepted { .. }
    ));
    wait(&mut client, &id, Status::Completed).await;

    let Response::Session { session: sess } = ask(
        &mut client,
        Request::Session {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!("session response")
    };
    let Response::ChangeSummary { summary } = ask(
        &mut client,
        Request::ChangeSummary {
            project_id: sess.project_id,
            session_id: Some(id),
            path: None,
            offset: None,
            ack_rev: None,
        },
    )
    .await
    else {
        panic!("task change summary response")
    };
    assert!(
        summary.unavailable.is_none(),
        "second turn after pre-launch cancel must establish task baseline, got unavailable: {:?}",
        summary.unavailable
    );
    assert!(
        summary.entries.iter().any(|e| e.path == "task.txt"),
        "task summary must include task.txt change from turn 2, got: {:?}",
        summary.entries
    );
}

#[tokio::test]
async fn pre_launch_cancel_retries_after_sqlite_write_lock_and_recovers_stopped_and_queue() {
    use std::os::unix::fs::PermissionsExt;
    let project = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let real_git =
        String::from_utf8(Command::new("which").arg("git").output().unwrap().stdout).unwrap();
    let real_git = real_git.trim();
    let gate_dir = tempfile::tempdir().unwrap();
    let entered_marker = gate_dir.path().join("entered");
    let done_marker = gate_dir.path().join("done");
    let git_wrapper = bin_dir.path().join("git");
    std::fs::write(
        &git_wrapper,
        format!(
            "#!/bin/sh\nif [ ! -f \"{done}\" ]; then\n  touch \"{entered}\"\n  touch \"{done}\"\n  sleep 2\nfi\nexec \"{real_git}\" \"$@\"\n",
            done = done_marker.display(),
            entered = entered_marker.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&git_wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path_env = format!(
        "{}:{}",
        bin_dir.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let host = Host::start_with_environment(&[("PATH", std::ffi::OsStr::new(&path_env))]).await;
    std::fs::write(project.path().join("task.txt"), "before\n").unwrap();

    let mut client = host.client().await;
    let id = session(&mut client, project.path()).await;

    // Turn 1: send prompt and wait until pre-launch snapshot inventory is in progress.
    assert!(matches!(
        send(&mut client, &id, "locked-pre-cancel-1", "task-edit").await,
        Response::Accepted { .. }
    ));
    let marker_deadline = Instant::now() + Duration::from_secs(5);
    while !entered_marker.exists() {
        assert!(
            Instant::now() < marker_deadline,
            "pre-launch snapshot never entered git inventory"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Hold an external SQLite write lock so the initial pre-launch stop persist fails.
    let db_path = host.directory.path().join("state.sqlite");
    let locker = rusqlite::Connection::open(&db_path).unwrap();
    locker.execute_batch("BEGIN IMMEDIATE;").unwrap();

    let first_cancel = ask(
        &mut client,
        Request::Cancel {
            session_id: id.clone(),
        },
    )
    .await;
    assert!(
        matches!(&first_cancel, Response::Error { message, .. } if message.contains("locked") || message.contains("停止状态保存失败")),
        "first cancel under SQLite write lock must fail honestly, got: {first_cancel:?}"
    );
    assert_eq!(
        std::fs::read_to_string(project.path().join("task.txt")).unwrap(),
        "before\n",
        "pre-launch cancel must abort before launching the Agent"
    );

    // Verify atomic rollback: zero partial writes occurred while the write lock was held.
    let (recorded_not_started, paused): (Option<String>, bool) = {
        let reader = rusqlite::Connection::open(&db_path).unwrap();
        let not_started: Option<String> = reader
            .query_row(
                "SELECT confirmed_not_started FROM requests WHERE session_id=?1 AND id=?2",
                rusqlite::params![&id, "locked-pre-cancel-1"],
                |r| r.get(0),
            )
            .unwrap();
        let paused: bool = reader
            .query_row(
                "SELECT paused FROM message_queue_state WHERE session_id=?1",
                [&id],
                |r| r.get(0),
            )
            .unwrap_or(false);
        (not_started, paused)
    };
    assert_eq!(recorded_not_started, None);
    assert!(!paused);

    // Release the external write lock.
    locker.execute_batch("ROLLBACK;").unwrap();
    drop(locker);

    // A direct non-queued Send while the pre-launch stop is unpersisted must be rejected,
    // while a queued SendQueued enqueues safely without losing the pending stop, and
    // resuming the queue before retrying Cancel must be rejected.
    let direct_send = send(&mut client, &id, "direct-before-retry", "task-edit").await;
    assert!(
        matches!(direct_send, Response::Error { .. }),
        "direct non-queued Send before retrying failed pre-launch stop must fail, got: {direct_send:?}"
    );
    let queued_send = ask(
        &mut client,
        Request::SendQueued {
            session_id: id.clone(),
            request_id: "queued-after-lock-2".into(),
            text: "task-edit".into(),
            model: None,
            effort: None,
            permission_mode: None,
            provider: Some(continue_protocol::TurnProvider::Cli),
        },
    )
    .await;
    assert!(
        matches!(queued_send, Response::MessageQueued { duplicate: false }),
        "SendQueued while stop is pending must enqueue safely, got: {queued_send:?}"
    );
    let premature_resume = ask(
        &mut client,
        Request::ResumeMessageQueue {
            session_id: id.clone(),
            provider: Some(continue_protocol::TurnProvider::Cli),
        },
    )
    .await;
    assert!(
        matches!(premature_resume, Response::Error { .. }),
        "resuming queue before retrying failed pre-launch stop must be rejected, got: {premature_resume:?}"
    );

    // Retry Cancel now that the write lock is released: must succeed and persist atomically.
    let second_cancel = ask(
        &mut client,
        Request::Cancel {
            session_id: id.clone(),
        },
    )
    .await;
    assert!(
        matches!(second_cancel, Response::Ok),
        "second cancel after lock release must succeed, got: {second_cancel:?}"
    );

    // Immediately querying session status after Ok must already observe Stopped.
    let Response::Session { session: stopped } = ask(
        &mut client,
        Request::Session {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!("session response")
    };
    assert_eq!(stopped.status, Status::Stopped);

    // Queue must be paused with our queued follow-up waiting.
    let Response::MessageQueue {
        entries, paused, ..
    } = ask(
        &mut client,
        Request::MessageQueue {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!("queue response")
    };
    assert!(paused);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].request_id, "queued-after-lock-2");

    // Resuming the queue must dispatch the queued message, run it to completion,
    // and establish the session's task-level baseline.
    let resumed = ask(
        &mut client,
        Request::ResumeMessageQueue {
            session_id: id.clone(),
            provider: Some(continue_protocol::TurnProvider::Cli),
        },
    )
    .await;
    assert!(
        matches!(resumed, Response::MessageQueue { paused: false, .. }),
        "resuming queue after recovered stop must succeed, got: {resumed:?}"
    );
    wait(&mut client, &id, Status::Completed).await;

    let Response::ChangeSummary { summary } = ask(
        &mut client,
        Request::ChangeSummary {
            project_id: stopped.project_id,
            session_id: Some(id),
            path: None,
            offset: None,
            ack_rev: None,
        },
    )
    .await
    else {
        panic!("change summary response")
    };
    assert!(
        summary.unavailable.is_none(),
        "recovered queued turn must establish task baseline, got unavailable: {:?}",
        summary.unavailable
    );
    assert!(
        summary.entries.iter().any(|e| e.path == "task.txt"),
        "task summary must include task.txt change from resumed queued turn, got: {:?}",
        summary.entries
    );
}
