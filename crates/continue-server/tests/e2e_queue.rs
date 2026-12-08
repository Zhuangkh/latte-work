//! Message queue and delivery semantics E2E tests.
#![cfg(unix)]
mod common;
use common::*;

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
        provider: Some(continue_protocol::TurnProvider::Cli),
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
            provider: Some(continue_protocol::TurnProvider::Cli),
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
        matches!(ask(&mut client,Request::Subagents {session_id:id.clone(), offset: None}).await,Response::Subagents {tasks,..} if tasks.iter().any(|task|task.status==continue_protocol::SubagentStatus::Running))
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
        provider: Some(continue_protocol::TurnProvider::Cli),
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
        .env("CONTINUE_AGENT_ENV", "inherit")
        .env(
            "CONTINUE_CLAUDE",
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
                provider: Some(continue_protocol::TurnProvider::Cli)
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
                provider: Some(continue_protocol::TurnProvider::Cli)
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
    use continue_protocol::{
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
        continue_client::request_with_app_provider(&shared, queued, |_| async {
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
        continue_client::request_with_app_provider(&shared, resume, |_| async {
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
        .env("CONTINUE_AGENT_ENV", "inherit")
        .env(
            "CONTINUE_CLAUDE",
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
            provider: Some(continue_protocol::TurnProvider::Cli),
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
                    provider: Some(continue_protocol::TurnProvider::Cli)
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
            provider: Some(continue_protocol::TurnProvider::Cli),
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
        let response = continue_client::request_with_app_provider(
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
