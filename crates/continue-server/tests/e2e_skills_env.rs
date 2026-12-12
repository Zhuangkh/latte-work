//! Skills, agent environment, titles, and composer predictions E2E tests.
#![cfg(unix)]
mod common;
use common::*;
#[path = "support/environment.rs"]
mod environment_e2e;
#[path = "support/prediction_admission.rs"]
mod prediction_admission_e2e;
#[path = "support/prediction_reads.rs"]
mod prediction_reads_e2e;
#[path = "support/predictions.rs"]
mod predictions_e2e;
#[path = "support/titles.rs"]
mod titles_e2e;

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
        ("CONTINUE_AGENT_ENV", std::ffi::OsStr::new("shell")),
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
            provider_selection: None,
            provider_name: None,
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
async fn skill_management_is_host_local_reversible_and_prompt_free() {
    use continue_protocol::{SkillScope, SkillState};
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
    assert!(!home.path().join(".agents/skills/continue-context").exists());
    assert!(!config.join("skills/continue-context").exists());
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
    use continue_protocol::SkillScope;
    let home = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let packages = tempfile::tempdir().unwrap();
    let host = Host::start_with_environment(&[("HOME", home.path().as_os_str())]).await;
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
                        provider_selection: None,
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
                        provider_selection: None,
                        provider_name: None,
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
    use continue_protocol::SkillImportFile;
    let home = tempfile::tempdir().unwrap();
    let host = Host::start_with_environment(&[("HOME", home.path().as_os_str())]).await;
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
    assert_eq!(entry.scope, continue_protocol::SkillScope::System);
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
