//! Core server E2E tests: session routing, history, approvals, and state.
#![cfg(unix)]
mod common;
use common::*;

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
                provider_selection: None,
                provider_name: None,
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
    for path in ["relative", "/missing-continue-test-directory"] {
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
        hello(
            ask(
                &mut a,
                Request::Hello {
                    version: VERSION,
                    timeout_profile: None
                }
            )
            .await
        ),
        hello(
            ask(
                &mut b,
                Request::Hello {
                    version: VERSION,
                    timeout_profile: None
                }
            )
            .await
        )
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
                agent: "unknown".into(),
                provider_selection: None,
                provider_name: None,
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
    let resource = continue_protocol::lifecycle::Resource::AgentSession(id.clone());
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
            expected_last_event_seq: None,
            expected_state_seq: None,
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
        ask(&mut client, Request::MarkSessionUnread { session_id: id.clone(), unread: false, expected_last_event_seq: None, expected_state_seq: None }).await,
        Response::Session { session } if !session.unread
    ));
    let mut other = host.client().await;
    assert!(matches!(
        ask(&mut other, Request::Poll { session_id: id, after: 0.0 }).await,
        Response::Events { session, .. } if !session.unread
    ));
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

#[tokio::test]
async fn user_questions_are_not_permissions_and_answers_are_bound_single_use_and_persisted() {
    use continue_protocol::QuestionAnswer;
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
            provider_selection: None,
            provider_name: None,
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
                target: continue_protocol::ChangePreviewTarget::Task {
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
            provider: Some(continue_protocol::TurnProvider::Cli),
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
            provider_selection: None,
            provider_name: None,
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
            provider: Some(continue_protocol::TurnProvider::Cli),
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
        .prefix("ct-home-")
        .tempdir_in("/tmp")
        .unwrap();
    let project_dir = home.path().join("my-local-repo");
    std::fs::create_dir_all(&project_dir).unwrap();

    let data_dir = home.path().join(".latte/continue/data");
    let mut server_proc = Command::new(env!("CARGO_BIN_EXE_latte-continue-server"))
        .arg("serve")
        .env("HOME", home.path())
        .env("CONTINUE_AGENT_ENV", "inherit")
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
