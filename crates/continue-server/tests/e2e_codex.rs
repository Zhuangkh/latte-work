//! Codex adapter E2E tests.
#![cfg(unix)]
mod common;
use common::*;
#[path = "support/codex.rs"]
mod codex_e2e;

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
                provider: Some(continue_protocol::TurnProvider::Cli),
                provider_selection: None,
            },
        )
        .await;
        match response {
            Response::AgentCommands { commands } => {
                assert!(commands.iter().any(|c| {
                    c.name == "compact"
                        && c.kind == Some(continue_protocol::AgentCommandKind::Command)
                }));
                assert!(commands.iter().any(|c| {
                    c.name == "review"
                        && c.kind == Some(continue_protocol::AgentCommandKind::Command)
                }));
                assert!(commands.iter().any(|c| {
                    c.name == builtin_skill
                        && c.display_name.as_deref() == Some(builtin_label)
                        && c.kind == Some(continue_protocol::AgentCommandKind::Skill)
                }));
                assert!(commands.iter().any(|c| {
                    c.name == repo_slug
                        && c.kind == Some(continue_protocol::AgentCommandKind::Skill)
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
                provider_selection: None,
                provider_name: None,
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
            provider: Some(continue_protocol::TurnProvider::Cli),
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
