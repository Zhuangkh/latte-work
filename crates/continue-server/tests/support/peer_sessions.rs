use super::*;
use continue_client::peer_router::{PeerHostDescriptor, StaticPeerHub};
use continue_protocol::{SkillScope, SkillState};
use std::{sync::Arc, time::Duration};
use tokio::sync::Mutex;

fn assistant_text(events: &[continue_protocol::Event]) -> String {
    events
        .iter()
        .filter_map(|e| match &e.event {
            EventKind::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn with_session_mention(prompt: &str, host_id: &str, host_name: &str, session_id: &str) -> String {
    let manifest = serde_json::json!([
        {
            "path": format!("session://{host_id}/{session_id}?h={host_name}"),
            "type": "file",
            "name": "Referenced Session",
            "offset": 0
        }
    ]);
    format!("{prompt}\n\n引用（相对项目；绝对路径在当前主机，按现有权限读取）：\n{manifest}")
}

async fn run_turn(client: &mut Client, session_id: &str, req_id: &str, prompt: &str) -> String {
    let cursor = match ask(
        client,
        Request::Poll {
            session_id: session_id.into(),
            after: 0.0,
        },
    )
    .await
    {
        Response::Events { events, .. } => events.last().map_or(0.0, |e| e.seq),
        other => panic!("unexpected poll response: {other:?}"),
    };
    assert!(matches!(
        send(client, session_id, req_id, prompt).await,
        Response::Accepted { duplicate: false }
    ));
    let all_events = wait(client, session_id, Status::Completed).await;
    let mut turn_events = Vec::new();
    let mut seen_own_user = false;
    for ev in all_events.into_iter().filter(|e| e.seq > cursor) {
        match &ev.event {
            EventKind::User { request_id, .. }
            | EventKind::QueuedMessageSent { request_id, .. } => {
                if request_id == req_id {
                    seen_own_user = true;
                } else if seen_own_user {
                    break;
                }
            }
            _ if seen_own_user => turn_events.push(ev),
            _ => {}
        }
    }
    assistant_text(&turn_events)
}

#[tokio::test]
async fn cross_host_peer_bridge_cli_redaction_and_offline_snapshot_fallback() {
    let local_host = Host::start().await;
    let devbox_host = Host::start().await;

    let mut local_ctl = local_host.client().await;
    let mut devbox_ctl = devbox_host.client().await;

    // 1. Verify Hello advertises `peer_sessions: true` and `Continue Sessions` is exposed under Platform skills.
    assert!(matches!(
        ask(
            &mut devbox_ctl,
            Request::Hello {
                version: VERSION,
                timeout_profile: None
            }
        )
        .await,
        Response::Hello {
            peer_sessions: true,
            ..
        }
    ));
    match ask(&mut devbox_ctl, Request::Skills { project_id: None }).await {
        Response::Skills { skills, .. } => {
            let sessions_skill = skills
                .iter()
                .find(|s| s.id == "platform:latte-continue-sessions")
                .expect("Continue Sessions must be exposed as a Platform built-in skill");
            assert_eq!(sessions_skill.scope, SkillScope::Platform);
            assert_eq!(sessions_skill.state, SkillState::Enabled);
            assert_eq!(sessions_skill.name, "Continue Sessions");
        }
        other => panic!("expected Skills response, got {other:?}"),
    }

    // 2. Wire up the duplex peer hub between `local` and `devbox`.
    let hub = StaticPeerHub::new();
    let local_meta = Arc::new(Mutex::new(local_host.client().await));
    let devbox_meta = Arc::new(Mutex::new(devbox_host.client().await));
    hub.upsert(PeerHostDescriptor {
        host_id: "local".into(),
        host_name: "本机".into(),
        client: Some(local_meta.clone()),
        launch_config: None,
    });
    hub.upsert(PeerHostDescriptor {
        host_id: "devbox".into(),
        host_name: "devbox".into(),
        client: Some(devbox_meta.clone()),
        launch_config: None,
    });

    let mut local_bridge = local_host.client().await;
    local_bridge
        .enable_peer_bridge(
            "local".into(),
            "本机".into(),
            hub.handler_for("local".into()),
        )
        .await
        .expect("register local peer bridge");

    let mut devbox_bridge = devbox_host.client().await;
    devbox_bridge
        .enable_peer_bridge(
            "devbox".into(),
            "devbox".into(),
            hub.handler_for("devbox".into()),
        )
        .await
        .expect("register devbox peer bridge");

    // 3. Populate visible and hidden projects/sessions on `local` and `devbox`.
    let local_proj_dir = tempfile::tempdir().unwrap();
    let local_sess = session(&mut local_ctl, local_proj_dir.path()).await;
    run_turn(
        &mut local_ctl,
        &local_sess,
        "local-turn-1",
        "echo-reply:MR 1 评审结论：双工通道正常，切勿泄露 Authorization: Bearer super-secret-jwt-token 或 sk-1234567890abcdefghijklmnop。",
    )
    .await;
    assert!(matches!(
        ask(
            &mut local_ctl,
            Request::RenameSession {
                session_id: local_sess.clone(),
                title: "深度评审 dot-bench MR 1".into(),
                provider: None,
            }
        )
        .await,
        Response::Session { .. }
    ));

    let unreferenced_sess = match ask(&mut local_ctl, Request::Projects).await {
        Response::Projects { projects } => {
            let pid = projects.into_iter().next().unwrap().id;
            match ask(
                &mut local_ctl,
                Request::CreateSession {
                    project_id: pid,
                    agent: "claude".into(),
                    provider_selection: None,
                    provider_name: None,
                },
            )
            .await
            {
                Response::Session { session } => session.id,
                other => panic!("{other:?}"),
            }
        }
        other => panic!("{other:?}"),
    };
    run_turn(
        &mut local_ctl,
        &unreferenced_sess,
        "unref-turn-1",
        "echo-reply:未被用户显式 @ 引用的普通对话。",
    )
    .await;

    let devbox_proj_dir = tempfile::tempdir().unwrap();
    let devbox_sess = session(&mut devbox_ctl, devbox_proj_dir.path()).await;
    run_turn(
        &mut devbox_ctl,
        &devbox_sess,
        "dev-turn-1",
        "echo-reply:Always-On Agents 架构要点已整理完成。",
    )
    .await;
    assert!(matches!(
        ask(
            &mut devbox_ctl,
            Request::RenameSession {
                session_id: devbox_sess.clone(),
                title: "深度研究 Always-On Agents".into(),
                provider: None,
            }
        )
        .await,
        Response::Session { .. }
    ));

    // 4. Before any user `@` mention, accessing or messaging `local_sess` from `devbox_sess` MUST be rejected!
    let unauthorized_show = run_turn(
        &mut devbox_ctl,
        &devbox_sess,
        "cli-unauth-show",
        &format!("latte-continue:show local/{local_sess}"),
    )
    .await;
    assert!(
        unauthorized_show.starts_with("ERR(") && unauthorized_show.contains("未获授权"),
        "expected unauthorized error before @ mention, got: {unauthorized_show}"
    );
    let unauthorized_send = run_turn(
        &mut devbox_ctl,
        &devbox_sess,
        "cli-unauth-send",
        &format!("latte-continue:send local/{local_sess} '不应允许未引用发送'"),
    )
    .await;
    assert!(
        unauthorized_send.starts_with("ERR(") && unauthorized_send.contains("未获授权"),
        "expected unauthorized send error before @ mention, got: {unauthorized_send}"
    );

    // 5. User explicitly `@`-mentions `local_sess` in `devbox_sess`, unlocking read/list/search/status!
    let show_out = run_turn(
        &mut devbox_ctl,
        &devbox_sess,
        "cli-show-live",
        &with_session_mention(
            &format!("latte-continue:show local/{local_sess}"),
            "local",
            "local",
            &local_sess,
        ),
    )
    .await;
    assert!(show_out.contains("<continue-session-reference"));
    assert!(show_out.contains("source=\"live\""));
    assert!(show_out.contains("MR 1 评审结论：双工通道正常"));
    assert!(show_out.contains("[redacted]"));
    assert!(!show_out.contains("super-secret-jwt-token"));
    assert!(!show_out.contains("sk-1234567890abcdefghijklmnop"));

    // `list` only returns explicitly `@`-referenced conversations, NEVER `unreferenced_sess`.
    let list_json: serde_json::Value = serde_json::from_str(
        &run_turn(
            &mut devbox_ctl,
            &devbox_sess,
            "cli-list",
            "latte-continue:list --json",
        )
        .await,
    )
    .expect("valid list json");
    let listed_ids: Vec<&str> = list_json["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["session_id"].as_str())
        .collect();
    assert!(listed_ids.contains(&local_sess.as_str()));
    assert!(!listed_ids.contains(&unreferenced_sess.as_str()));

    // `status` queries live session state across hosts.
    let status_json: serde_json::Value = serde_json::from_str(
        &run_turn(
            &mut devbox_ctl,
            &devbox_sess,
            "cli-status",
            &format!("latte-continue:status local/{local_sess} --json"),
        )
        .await,
    )
    .expect("valid status json");
    assert_eq!(status_json["status"]["meta"]["status"], "completed");
    assert_eq!(status_json["status"]["total_turns"], 1);

    // 6. Cross-host `event` writes a durable `Notice` and marks `local_sess` unread without spawning a turn.
    let event_json: serde_json::Value = serde_json::from_str(
        &run_turn(
            &mut devbox_ctl,
            &devbox_sess,
            "cli-event",
            &format!("latte-continue:event local/{local_sess} '压测基线已对齐' --json"),
        )
        .await,
    )
    .expect("valid event json");
    assert_eq!(event_json["outcome"]["delivery"], "notice");
    match ask(
        &mut local_ctl,
        Request::Poll {
            session_id: local_sess.clone(),
            after: 0.0,
        },
    )
    .await
    {
        Response::Events {
            session, events, ..
        } => {
            assert!(session.unread);
            assert!(events.iter().any(|ev| matches!(
                &ev.event,
                EventKind::Notice { text } if text.contains("压测基线已对齐") && text.contains("Always-On Agents")
            )));
        }
        other => panic!("{other:?}"),
    }

    // 7. Cross-host `send` wakes `local_sess` (hop=1), grants `local_sess` a 1-hop return channel back
    //    to `devbox_sess` (hop=2), and automatically downgrades a 3rd automatic bounce to a Notice!
    assert!(matches!(
        ask(
            &mut devbox_ctl,
            Request::CloseAgentSession {
                session_id: devbox_sess.clone(),
                only_if_idle: None,
            }
        )
        .await,
        Response::Ok
    ));
    let bounce_cmd = format!(
        "latte-continue:send local/{local_sess} \"latte-continue:send devbox/{devbox_sess} \\\"latte-continue:send local/{local_sess} 'echo-reply:不应触发第三跳'\\\"\" --json"
    );
    let send_out: serde_json::Value = serde_json::from_str(
        &run_turn(&mut devbox_ctl, &devbox_sess, "cli-send-chain", &bounce_cmd).await,
    )
    .expect("valid send json");
    assert_eq!(send_out["outcome"]["delivery"], "started");
    assert_eq!(send_out["outcome"]["hop"], 1);

    // Wait for both `local_sess` (hop 1) and `devbox_sess` (hop 2 reply) to settle, and verify the 3rd hop downgraded to Notice!
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let local_events = match ask(
            &mut local_ctl,
            Request::Poll {
                session_id: local_sess.clone(),
                after: 0.0,
            },
        )
        .await
        {
            Response::Events { events, .. } => events,
            other => panic!("{other:?}"),
        };
        let downgraded_found = local_events.iter().any(|ev| matches!(
            &ev.event,
            EventKind::Notice { text } if text.contains("自动交互已达") && text.contains("转为通知")
        ));
        if downgraded_found {
            assert!(
                !local_events.iter().any(|ev| matches!(
                    &ev.event,
                    EventKind::Text { text } if text == "不应触发第三跳"
                )),
                "hop limit must prevent spawning a 3rd automatic turn"
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for 2-hop chain and 3rd-hop notice downgrade"
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    wait(&mut devbox_ctl, &devbox_sess, Status::Completed).await;

    // 7b. Cross-host `send` scrubs source-host provider credentials and inline tokens before leaving
    //     the source host, and same-host `send` fails explicitly on Provider errors without falling back to default CLI!
    assert!(matches!(
        ask(
            &mut devbox_ctl,
            Request::SaveProvider {
                provider: continue_protocol::ProviderDraft {
                    id: None,
                    name: "DevboxGateway".into(),
                    protocol: continue_protocol::ProviderProtocol::AnthropicMessages,
                    base_url: "https://api.example.com".into(),
                    auth: continue_protocol::ProviderAuth::ApiKey,
                    credential: Some("devbox-source-only-secret-key-998877".into()),
                    model: "claude-sonnet-4-5".into(),
                    models: vec!["claude-sonnet-4-5".into()],
                    model_labels: Default::default(),
                    models_1m: Vec::new(),
                },
            }
        )
        .await,
        Response::Providers { .. }
    ));
    assert!(matches!(
        ask(
            &mut local_ctl,
            Request::RenameSession {
                session_id: local_sess.clone(),
                title: "本地基准 sk-local_target_title_secret_1234567890abcdef".into(),
                provider: Some(continue_protocol::TurnProvider::Cli),
            },
        )
        .await,
        Response::Session { .. }
    ));
    let secret_send: serde_json::Value = serde_json::from_str(
        &run_turn(
            &mut devbox_ctl,
            &devbox_sess,
            "cli-send-secret-scrub",
            &format!(
                "latte-continue:send local/{local_sess} 'echo-reply:携带源端凭据 devbox-source-only-secret-key-998877 与 Bearer inline-secret-token-abcdef' --json"
            ),
        )
        .await,
    )
    .expect("valid secret send json");
    assert_eq!(secret_send["outcome"]["delivery"], "started");
    assert!(
        !secret_send["outcome"]["target_title"]
            .as_str()
            .unwrap_or_default()
            .contains("local_target_title_secret"),
        "SessionSendOutcome.target_title must redact target-host secrets before returning to source host: {secret_send}"
    );
    let local_after_secret = wait(&mut local_ctl, &local_sess, Status::Completed).await;
    assert!(
        local_after_secret.iter().all(|ev| match &ev.event {
            EventKind::User { text, .. } | EventKind::Text { text } => {
                !text.contains("devbox-source-only-secret-key-998877")
                    && !text.contains("inline-secret-token-abcdef")
            }
            _ => true,
        }),
        "cross-host send must redact source-host provider credentials before leaving source host"
    );

    hub.upsert(PeerHostDescriptor {
        host_id: "local".into(),
        host_name: "本机".into(),
        client: Some(local_meta.clone()),
        launch_config: Some(Arc::new(|_| {
            Box::pin(async { Err("自定义 Provider 凭据不可用".into()) })
        })),
    });
    let provider_err_attempt = run_turn(
        &mut local_ctl,
        &local_sess,
        "cli-same-host-provider-err",
        &with_session_mention(
            &format!(
                "latte-continue:send local/{unreferenced_sess} 'echo-reply:绝不能降级到默认CLI'"
            ),
            "local",
            "本机",
            &unreferenced_sess,
        ),
    )
    .await;
    assert!(
        provider_err_attempt.starts_with("ERR(")
            && provider_err_attempt.contains("自定义 Provider 凭据不可用"),
        "same-host send must fail explicitly on provider error rather than falling back to default CLI, got: {provider_err_attempt}"
    );
    let unref_events = match ask(
        &mut local_ctl,
        Request::Poll {
            session_id: unreferenced_sess.clone(),
            after: 0.0,
        },
    )
    .await
    {
        Response::Events { events, .. } => events,
        other => panic!("{other:?}"),
    };
    assert!(
        !unref_events.iter().any(|ev| matches!(
            &ev.event,
            EventKind::User { text, .. } if text.contains("绝不能降级到默认CLI")
        )),
        "target session must not receive or run turn when provider resolution failed"
    );
    hub.upsert(PeerHostDescriptor {
        host_id: "local".into(),
        host_name: "本机".into(),
        client: Some(local_meta.clone()),
        launch_config: None,
    });

    // 8. Cross-host `watch` across a >4.5s bridge disconnect:
    //    start a slow turn on `local_sess`, subscribe from `devbox_sess`, drop `local_bridge`
    //    while `local_sess` finishes and keep the bridge down for 4.8s (exceeding the old 4.2s drop window),
    //    then reconnect and verify the completion Notice still arrives immediately!
    assert!(matches!(
        send(
            &mut local_ctl,
            &local_sess,
            "slow-watched-turn",
            "sleep-echo:800:长耗时基准评测全部通过，得分 98.5"
        )
        .await,
        Response::Accepted { duplicate: false }
    ));
    let watch_json: serde_json::Value = serde_json::from_str(
        &run_turn(
            &mut devbox_ctl,
            &devbox_sess,
            "cli-watch",
            &format!(
                "latte-continue:watch local/{local_sess} --mode notice --note '等待基准结果' --json"
            ),
        )
        .await,
    )
    .expect("valid watch json");
    assert_eq!(watch_json["outcome"]["already_settled"], false);

    drop(local_bridge);
    wait(&mut local_ctl, &local_sess, Status::Completed).await;
    tokio::time::sleep(Duration::from_millis(4800)).await;

    let mut local_bridge = local_host.client().await;
    local_bridge
        .enable_peer_bridge(
            "local".into(),
            "本机".into(),
            hub.handler_for("local".into()),
        )
        .await
        .expect("reconnect local peer bridge");

    let watch_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let dev_events = match ask(
            &mut devbox_ctl,
            Request::Poll {
                session_id: devbox_sess.clone(),
                after: 0.0,
            },
        )
        .await
        {
            Response::Events { events, .. } => events,
            other => panic!("{other:?}"),
        };
        if dev_events.iter().any(|ev| {
            matches!(
                &ev.event,
                EventKind::Notice { text }
                    if text.contains("长耗时基准评测全部通过，得分 98.5")
                        && text.contains("等待基准结果")
            )
        }) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < watch_deadline,
            "timed out waiting for cross-host watcher completion notice"
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    // 8b. Same-host `latte-continue send` while the desktop bridge is disconnected must fail
    //     explicitly for BOTH existing CLI sessions and brand-new unstarted draft sessions.
    drop(local_bridge);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let draft_target_dir = tempfile::tempdir().unwrap();
    let draft_target_sess = session(&mut local_ctl, draft_target_dir.path()).await;
    let disconnected_existing_send = run_turn(
        &mut local_ctl,
        &local_sess,
        "cli-same-host-bridge-disconnected-existing",
        &format!("latte-continue:send local/{unreferenced_sess} 'echo-reply:断桥后绝不能用错账号'"),
    )
    .await;
    assert!(
        disconnected_existing_send.starts_with("ERR(")
            && disconnected_existing_send.contains("桌面端桥接当前未连接"),
        "same-host send to existing session after bridge disconnect must fail explicitly, got: {disconnected_existing_send}"
    );
    let unref_after_disconnect = match ask(
        &mut local_ctl,
        Request::Poll {
            session_id: unreferenced_sess.clone(),
            after: 0.0,
        },
    )
    .await
    {
        Response::Events { events, .. } => events,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        unref_after_disconnect.len(),
        unref_events.len(),
        "existing target session must receive no new events when bridge is disconnected"
    );

    let disconnected_draft_send = run_turn(
        &mut local_ctl,
        &local_sess,
        "cli-same-host-bridge-disconnected-draft",
        &with_session_mention(
            &format!(
                "latte-continue:send local/{draft_target_sess} 'echo-reply:草稿会话断桥绝不能启动默认CLI'"
            ),
            "local",
            "本机",
            &draft_target_sess,
        ),
    )
    .await;
    assert!(
        disconnected_draft_send.starts_with("ERR(")
            && disconnected_draft_send.contains("桌面端桥接当前未连接"),
        "same-host send to draft session after bridge disconnect must fail explicitly, got: {disconnected_draft_send}"
    );
    let draft_after_disconnect = match ask(
        &mut local_ctl,
        Request::Poll {
            session_id: draft_target_sess,
            after: 0.0,
        },
    )
    .await
    {
        Response::Events { events, .. } => events,
        other => panic!("{other:?}"),
    };
    assert!(
        draft_after_disconnect.is_empty(),
        "draft target session must remain untouched when bridge is disconnected"
    );
    let mut local_bridge = local_host.client().await;
    local_bridge
        .enable_peer_bridge(
            "local".into(),
            "本机".into(),
            hub.handler_for("local".into()),
        )
        .await
        .expect("reconnect local peer bridge after same-host disconnect check");
    let _keep_local_bridge = &local_bridge;

    // 9. Disabling `Continue Sessions` under Platform skills immediately gates `latte-continue`!
    assert!(matches!(
        ask(
            &mut devbox_ctl,
            Request::SetSkillState {
                project_id: None,
                id: "platform:latte-continue-sessions".into(),
                state: SkillState::Disabled,
                expected_state: SkillState::Enabled,
            }
        )
        .await,
        Response::Skills { .. }
    ));
    let disabled_attempt = run_turn(
        &mut devbox_ctl,
        &devbox_sess,
        "cli-skill-disabled",
        &format!("latte-continue:status local/{local_sess}"),
    )
    .await;
    assert!(
        disabled_attempt.starts_with("ERR(") && disabled_attempt.contains("Continue Sessions"),
        "disabling Continue Sessions skill must block CLI socket calls, got: {disabled_attempt}"
    );
    assert!(matches!(
        ask(
            &mut devbox_ctl,
            Request::SetSkillState {
                project_id: None,
                id: "platform:latte-continue-sessions".into(),
                state: SkillState::Enabled,
                expected_state: SkillState::Disabled,
            }
        )
        .await,
        Response::Skills { .. }
    ));

    // 10. Stage a snapshot of a `local` session onto `devbox`, user `@`-mentions it, take `local` offline,
    //     and verify `devbox` still reads overview + turn detail from `cached-snapshot`.
    let visible_proj_id = match ask(&mut local_ctl, Request::Projects).await {
        Response::Projects { projects } => projects.into_iter().next().unwrap().id,
        other => panic!("{other:?}"),
    };
    let offline_sess = match ask(
        &mut local_ctl,
        Request::CreateSession {
            project_id: visible_proj_id,
            agent: "claude".into(),
            provider_selection: None,
            provider_name: None,
        },
    )
    .await
    {
        Response::Session { session } => session.id,
        other => panic!("{other:?}"),
    };
    run_turn(
        &mut local_ctl,
        &offline_sess,
        "offline-turn-1",
        "echo-reply:离线快照回退验证通过：即使笔记本休眠也能读取。",
    )
    .await;
    let mut snapshot = match ask(
        &mut local_ctl,
        Request::LocalSessionSnapshot {
            session_id: offline_sess.clone(),
        },
    )
    .await
    {
        Response::SessionSnapshot { snapshot } => *snapshot,
        other => panic!("expected SessionSnapshot, got {other:?}"),
    };
    snapshot.meta.host_id = "local".into();
    snapshot.meta.host_name = "本机".into();
    assert!(matches!(
        ask(
            &mut devbox_ctl,
            Request::StagePeerSessionSnapshots {
                snapshots: vec![snapshot],
            }
        )
        .await,
        Response::Ok
    ));

    hub.set_offline("local");
    drop(local_bridge);
    drop(local_meta);
    drop(local_ctl);
    drop(local_host);

    let cached_overview = run_turn(
        &mut devbox_ctl,
        &devbox_sess,
        "cli-show-cached",
        &with_session_mention(
            &format!("latte-continue:show local/{offline_sess}"),
            "local",
            "本机",
            &offline_sess,
        ),
    )
    .await;
    assert!(cached_overview.contains("source=\"cached-snapshot\""));
    assert!(cached_overview.contains("离线快照回退验证通过"));

    let cached_turn = run_turn(
        &mut devbox_ctl,
        &devbox_sess,
        "cli-turn-cached",
        &format!("latte-continue:turn local/{offline_sess} 1"),
    )
    .await;
    assert!(cached_turn.contains("source=\"cached-snapshot\""));
    assert!(cached_turn.contains("即使笔记本休眠也能读取"));
}
