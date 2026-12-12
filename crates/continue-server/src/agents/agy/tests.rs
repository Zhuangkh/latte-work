use super::*;

fn wire(actions: &[Action]) -> Value {
    let [Action::Write(bytes)] = actions else {
        panic!("expected one ACP frame")
    };
    serde_json::from_slice(bytes).unwrap()
}

fn running() -> Agy {
    let mut agy = Agy {
        session: Some("s".into()),
        ready: true,
        ..Default::default()
    };
    agy.advance(Input::Start { prompt: "fixture" }).unwrap();
    agy
}

fn request(tool: Value) -> Value {
    json!({"sessionId":"s","toolCall":tool,"options":[{"kind":"allow_once","optionId":"once"}]})
}

fn cancelled(actions: &[Action], id: Value) {
    assert_eq!(
        wire(actions),
        json!({"jsonrpc":"2.0","id":id,"result":{"outcome":{"outcome":"cancelled"}}})
    );
}

#[test]
fn terminal_permission_snapshots_close_the_tool() {
    for status in ["completed", "failed"] {
        let mut agy = running();
        let mut tool =
            json!({"toolCallId":"t","title":"Read","rawInput":{"path":"demo"},"status":status});
        cancelled(
            &agy.permission(&json!(1), &request(tool.clone())).unwrap(),
            json!(1),
        );
        tool.as_object_mut().unwrap().remove("status");
        cancelled(
            &agy.permission(&json!(2), &request(tool)).unwrap(),
            json!(2),
        );
    }
}

#[test]
fn old_tools_stay_closed_across_prompts_but_rpc_ids_can_be_reused() {
    let mut agy = running();
    let params =
        |tool| request(json!({"toolCallId":tool,"title":"Read","rawInput":{"path":"demo"}}));
    assert!(matches!(
        &agy.permission(&json!(23), &params("old")).unwrap()[..],
        [Action::Approval { .. }]
    ));
    agy.tool_update(&json!({"toolCallId":"old","status":"completed"}))
        .unwrap();
    agy.message(r#"{"jsonrpc":"2.0","id":1,"result":{"stopReason":"end_turn"}}"#)
        .unwrap();
    agy.advance(Input::Start { prompt: "next" }).unwrap();
    cancelled(
        &agy.permission(&json!(23), &params("old")).unwrap(),
        json!(23),
    );
    for (rpc, tool) in [(23, "new"), (24, "parallel")] {
        assert!(
            matches!(&agy.permission(&json!(rpc),&params(tool)).unwrap()[..], [Action::Approval{tool_use_id:Some(id),..}] if id==tool)
        );
    }
}

#[test]
fn decided_rpc_id_can_identify_another_tool_in_the_same_turn() {
    let mut agy = running();
    for tool in ["first", "second"] {
        let actions = agy
            .permission(
                &json!(12),
                &request(json!({"toolCallId":tool,"title":"Read","rawInput":{"path":tool}})),
            )
            .unwrap();
        assert!(matches!(&actions[..], [Action::Approval{tool_use_id:Some(id),..}] if id==tool));
        let response = wire(
            &agy.advance(Input::Approval {
                id: "12",
                allow: true,
                input: Value::Null,
            })
            .unwrap(),
        );
        assert_eq!(
            response["result"]["outcome"],
            json!({"outcome":"selected","optionId":"once"})
        );
    }
    let actions = agy
        .message(r#"{"jsonrpc":"2.0","id":1,"result":{"stopReason":"end_turn"}}"#)
        .unwrap();
    assert!(
        !actions
            .iter()
            .any(|action| matches!(action, Action::Write(_) | Action::WithdrawApproval(_)))
    );
}

#[test]
fn locations_and_progress_preserve_the_shell_command() {
    let mut agy = running();
    agy.tool_update(
        &json!({"toolCallId":"t","title":"Bash","rawInput":{"command":"list-fixtures"}}),
    )
    .unwrap();
    agy.tool_update(&json!({"toolCallId":"t","locations":[{"path":"demo"}]}))
        .unwrap();
    let actions = agy
        .permission(
            &json!(3),
            &request(json!({"toolCallId":"t","content":[{"type":"text","text":"Waiting"}]})),
        )
        .unwrap();
    assert!(
        matches!(&actions[..], [Action::Approval{input,..}] if input["command"]=="list-fixtures")
    );
}

#[test]
fn empty_targets_and_commands_cannot_be_approved() {
    for (title, input) in [
        ("Read", json!({"path":" "})),
        ("Bash", json!({"command":" "})),
    ] {
        let mut agy = running();
        cancelled(
            &agy.permission(
                &json!(4),
                &request(json!({"toolCallId":"t","title":title,"rawInput":input})),
            )
            .unwrap(),
            json!(4),
        );
    }
}

#[test]
fn waiting_text_cannot_identify_a_file_operation() {
    let mut agy = running();
    cancelled(&agy.permission(&json!(5), &request(json!({"toolCallId":"t","title":"Read","content":[{"type":"content","content":{"type":"text","text":"Waiting for permission"}}]}))).unwrap(),json!(5));
}

#[test]
fn changed_or_unusable_shell_arguments_withdraw_the_old_grant() {
    for replacement in [
        json!({"rawInput":{"path":"unrelated"}}),
        json!({"rawInput":{"command":" "}}),
        json!({"rawInput":{"command":"x".repeat(5000)}}),
        json!({"title":"Read"}),
    ] {
        let mut agy = running();
        let original = request(
            json!({"toolCallId":"t","title":"Bash","rawInput":{"command":"list-fixtures"}}),
        );
        assert!(matches!(
            &agy.permission(&json!(7), &original).unwrap()[..],
            [Action::Approval { .. }]
        ));
        let mut snapshot = replacement;
        snapshot["toolCallId"] = json!("t");
        let actions = agy.tool_update(&snapshot).unwrap();
        assert!(
            actions
                .iter()
                .any(|action| matches!(action,Action::WithdrawApproval(id) if id=="7"))
        );
        assert!(
            agy.advance(Input::Approval {
                id: "7",
                allow: true,
                input: Value::Null
            })
            .is_err()
        );
        cancelled(
            &agy.permission(&json!(8), &request(json!({"toolCallId":"t"})))
                .unwrap(),
            json!(8),
        );
    }
}

#[test]
fn conflicting_snapshots_require_fresh_operation_details() {
    let mut agy = running();
    let shell =
        |command| request(json!({"toolCallId":"t","title":"Bash","rawInput":{"command":command}}));
    assert!(matches!(
        &agy.permission(&json!(1), &shell("first-fixture")).unwrap()[..],
        [Action::Approval { .. }]
    ));
    let actions = agy
        .permission(&json!(1), &shell("changed-fixture"))
        .unwrap();
    assert!(matches!(&actions[..], [Action::WithdrawApproval(id),Action::Write(_)] if id=="1"));
    cancelled(&actions[1..], json!(1));
    cancelled(
        &agy.permission(&json!(2), &request(json!({"toolCallId":"t"})))
            .unwrap(),
        json!(2),
    );
    assert!(
        matches!(&agy.permission(&json!(3), &shell("current-fixture")).unwrap()[..], [Action::Approval{input,..}] if input["command"]=="current-fixture")
    );
}

#[test]
fn file_locations_identify_a_target_without_native_raw_arguments() {
    let mut agy = running();
    let actions = agy
        .permission(
            &json!(6),
            &request(json!({"toolCallId":"r","kind":"read","locations":[{"path":"demo"}]})),
        )
        .unwrap();
    assert!(
        matches!(&actions[..], [Action::Approval{input,..}] if input["locations"][0]["path"]=="demo")
    );
}

#[test]
fn prompt_end_replies_to_each_outstanding_native_permission() {
    let mut agy = running();
    for id in [88, 89] {
        let actions = agy
            .permission(
                &json!(id),
                &request(
                    json!({"toolCallId":id.to_string(),"title":"Read","rawInput":{"path":"demo"}}),
                ),
            )
            .unwrap();
        assert!(matches!(&actions[..], [Action::Approval { .. }]));
    }
    let actions = agy
        .message(r#"{"jsonrpc":"2.0","id":1,"result":{"stopReason":"end_turn"}}"#)
        .unwrap();
    let mut replies = vec![];
    let mut withdrawals = vec![];
    for action in actions {
        match action {
            Action::Write(bytes) => {
                let msg: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(msg["result"]["outcome"], json!({"outcome":"cancelled"}));
                replies.push(msg["id"].as_i64().unwrap());
            }
            Action::WithdrawApproval(key) => withdrawals.push(key),
            _ => (),
        }
    }
    replies.sort();
    withdrawals.sort();
    assert_eq!(withdrawals, ["88", "89"]);
    assert_eq!(replies, [88, 89]);
}

#[test]
fn load_without_resume_ignores_history_and_never_substitutes_a_new_session() {
    let mut agy = Agy {
        cwd: "/fixture".into(),
        resume: Some("old".into()),
        ..Default::default()
    };
    assert_eq!(
        wire(&agy.advance(Input::Open).unwrap())["method"],
        "initialize"
    );
    let initialized = json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}});
    let load = wire(&agy.message(&initialized.to_string()).unwrap());
    assert_eq!(load["method"], "session/load");
    assert_eq!(load["params"]["sessionId"], "old");
    let historical = json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"old","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"historical"}}}});
    assert!(agy.message(&historical.to_string()).unwrap().is_empty());
    let different = json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"different"}});
    assert!(agy.message(&different.to_string()).is_err());
}

#[test]
fn resume_and_load_require_an_object_and_validate_any_returned_id() {
    for resume in [true, false] {
        for result in [
            Value::Null,
            json!(7),
            json!("s"),
            json!([]),
            json!({"sessionId": null}),
            json!({"sessionId":"other"}),
            json!({}),
            json!({"sessionId":"s"}),
        ] {
            let mut agy = Agy {
                resume: Some("s".into()),
                ..Default::default()
            };
            agy.advance(Input::Start { prompt: "once" }).unwrap();
            let capabilities = if resume {
                json!({"sessionCapabilities":{"resume":{}}})
            } else {
                json!({"loadSession":true})
            };
            let attach = agy.message(&json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":capabilities}}).to_string()).unwrap();
            assert_eq!(
                wire(&attach)["method"],
                if resume {
                    "session/resume"
                } else {
                    "session/load"
                }
            );
            let outcome = agy.message(&json!({"jsonrpc":"2.0","id":2,"result":result}).to_string());
            if result.is_object() && result.get("sessionId").is_none_or(|id| id == "s") {
                let actions = outcome.unwrap();
                assert!(
                    matches!(&actions[..], [Action::Ready,Action::NativeSession(id),Action::Write(_)] if id=="s")
                );
            } else {
                assert!(outcome.is_err(), "{result}");
                assert!(!agy.ready && agy.session.is_none() && agy.pending.is_none());
                assert_eq!(agy.next_id, 2);
            }
        }
    }
}

#[test]
fn sparse_permissions_require_action_and_target_and_ignore_finished_tools() {
    let mut agy = Agy {
        ready: true,
        session: Some("s".into()),
        ..Default::default()
    };
    agy.advance(Input::Start { prompt: "go" }).unwrap();
    let params = json!({"sessionId":"s","toolCall":{"toolCallId":"t"},"options":[{"kind":"allow_once","optionId":"yes"}]});
    assert_eq!(
        wire(&agy.permission(&json!(1), &params).unwrap())["result"]["outcome"]["outcome"],
        "cancelled"
    );
    agy.tool_update(&json!({"toolCallId":"t","title":"Read","rawInput":{"path":"demo"}}))
        .unwrap();
    assert!(
        matches!(&agy.permission(&json!(2),&params).unwrap()[..],[Action::Approval{tool,input,..}] if tool=="Read" && input["path"]=="demo")
    );
    let withdrawn = agy
        .tool_update(&json!({"toolCallId":"t","status":"failed"}))
        .unwrap();
    assert!(
        withdrawn
            .iter()
            .any(|action| matches!(action,Action::WithdrawApproval(id) if id=="2"))
    );
    assert_eq!(
        wire(&agy.permission(&json!(3), &params).unwrap())["result"]["outcome"]["outcome"],
        "cancelled"
    );
}

#[test]
fn default_settings_send_no_mutations_and_startup_cancel_discards_unsent_prompt() {
    let mut agy = Agy::default();
    agy.advance(Input::Start { prompt: "unsent" }).unwrap();
    assert!(
        agy.advance(Input::Interrupt)
            .unwrap()
            .iter()
            .any(|a| matches!(a, Action::Finished { failed: true, .. }))
    );
    let init = json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}});
    assert_eq!(
        wire(&agy.message(&init.to_string()).unwrap())["method"],
        "session/new"
    );
    let attach = json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"new"}});
    assert!(matches!(
        agy.message(&attach.to_string()).unwrap().as_slice(),
        [Action::Ready]
    ));
    assert!(
        matches!(agy.advance(Input::Start{prompt:"later"}).unwrap().as_slice(),[Action::NativeSession(id),Action::Write(_)] if id=="new")
    );
}

#[test]
fn model_must_be_confirmed_before_sending_the_prompt() {
    let mut agy = Agy {
        model: Some("carbon".into()),
        pending: Some((2, Request::Attach)),
        next_id: 2,
        prompt: Some("private task".into()),
        ..Default::default()
    };
    let options = json!([{"id":"model", "type":"select", "currentValue":"neon", "options":[{"value":"neon"},{"value":"carbon"}]}]);
    let attach =
        json!({"jsonrpc":"2.0", "id":2, "result":{"sessionId":"s","configOptions":options}});
    let selection = wire(&agy.message(&attach.to_string()).unwrap());
    assert_eq!(selection["method"], "session/set_config_option");
    assert_eq!(selection["params"]["value"], "carbon");
    let unchanged = json!({"jsonrpc":"2.0", "id":3, "result":{"configOptions":options}});
    assert!(agy.message(&unchanged.to_string()).is_err());
    assert!(!agy.ready);
}

#[test]
fn invalid_or_unbound_permission_options_cancel_and_expired_grants_fail() {
    let mut agy = Agy {
        ready: true,
        session: Some("s".into()),
        ..Default::default()
    };
    agy.advance(Input::Start { prompt: "go" }).unwrap();
    let opts = json!([{"optionId":"yes","kind":"allow_once"}]);
    let id = json!(17);
    for (session, options) in [
        ("other", opts.clone()),
        ("s", json!([{"optionId":"always","kind":"allow_always"}])),
        (
            "s",
            json!([{"optionId":"same","kind":"allow_once"},{"optionId":"same","kind":"allow_always"}]),
        ),
    ] {
        let params = json!({"sessionId":session,"toolCall":{"toolCallId":"t"},"options":options});
        let reply = wire(&agy.permission(&id, &params).unwrap());
        assert_eq!(reply["id"], id);
        assert_eq!(reply["result"]["outcome"], json!({"outcome":"cancelled"}));
    }
    let id = json!(18);
    let params = json!({"sessionId":"s","toolCall":{"toolCallId":"t","title":"Read","rawInput":{"path":"demo"}},"options":opts});
    assert!(matches!(
        agy.permission(&id, &params).unwrap().as_slice(),
        [Action::Approval { .. }]
    ));
    agy.message(&json!({"jsonrpc":"2.0","id":1,"result":{"stopReason":"end_turn"}}).to_string())
        .unwrap();
    assert!(
        agy.advance(Input::Approval {
            id: "18",
            allow: true,
            input: Value::Null
        })
        .is_err()
    );
}
