//! Protocol contract E2E: exported TypeScript types, v1 wire compatibility, and lifecycle envelopes.
use continue_protocol::{
    AgentEnvironment, Effort, EventKind, MAX_FRAME, ProviderAuth, ProviderProtocol,
    ProviderSnapshot, Request, Response, RpcTier, Session, Status, TimeoutPolicy, TimeoutProfile,
    TurnProvider, VERSION, lifecycle, rpc_tier,
};
use std::{path::PathBuf, process::Command};

#[test]
fn exported_typescript_protocol_matches_checked_in_ui_contract_without_leaking_lifecycle() {
    let binary = env!("CARGO_BIN_EXE_export-types");
    let output = Command::new(binary)
        .output()
        .expect("run export-types binary");
    assert!(output.status.success(), "export-types exited nonzero");
    let generated = String::from_utf8(output.stdout).expect("utf-8 protocol.ts");

    let checked_in = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/desktop/src/protocol.ts"),
    )
    .expect("read apps/desktop/src/protocol.ts");
    let extract_exports = |source: &str| -> Vec<String> {
        let mut names: Vec<String> = source
            .lines()
            .filter_map(|line| {
                line.strip_prefix("export type ")?
                    .split([' ', '=', '<'])
                    .next()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
            .collect();
        names.sort();
        names
    };
    let generated_exports = extract_exports(&generated);
    let checked_in_exports = extract_exports(&checked_in);
    assert!(!generated_exports.is_empty());
    assert_eq!(
        generated_exports, checked_in_exports,
        "exported TypeScript type declarations drifted; run `make types && make fmt`"
    );
    // Derive the exact serialized wire method/kind tags from `lifecycle::{Request,Response}` so
    // spelling matches the snake_case discriminated unions emitted into `protocol.ts`.
    let lifecycle_requests = [
        lifecycle::Request::ServerStatus,
        lifecycle::Request::PrepareUpgrade {
            server_id: "srv".into(),
        },
        lifecycle::Request::ClaimResources {
            owner_id: "owner".into(),
            resources: Vec::new(),
        },
        lifecycle::Request::AdoptResources {
            server_id: "srv".into(),
            previous_owner_id: "prev".into(),
            owner_id: "owner".into(),
            resources: Vec::new(),
        },
        lifecycle::Request::CloseOwnedResources {
            server_id: "srv".into(),
            owner_id: "owner".into(),
            resources: Vec::new(),
        },
    ];
    let lifecycle_responses = [
        lifecycle::Response::ServerStatus {
            server_id: "srv".into(),
            build_id: "build".into(),
            draining: false,
        },
        lifecycle::Response::UpgradeReady,
        lifecycle::Response::ResourcesClaimed,
        lifecycle::Response::ResourcesClosed,
        lifecycle::Response::ResourcesAdopted {
            resources: Vec::new(),
        },
    ];
    let mut forbidden_wire_tags = Vec::new();
    for req in &lifecycle_requests {
        let value = serde_json::to_value(req).expect("serialize lifecycle request");
        let method = value["method"]
            .as_str()
            .expect("lifecycle request has string `method` tag");
        forbidden_wire_tags.push(format!("\"{method}\""));
    }
    for resp in &lifecycle_responses {
        let value = serde_json::to_value(resp).expect("serialize lifecycle response");
        let kind = value["kind"]
            .as_str()
            .expect("lifecycle response has string `kind` tag");
        forbidden_wire_tags.push(format!("\"{kind}\""));
    }
    assert!(
        forbidden_wire_tags
            .iter()
            .any(|t| t == "\"prepare_upgrade\"")
    );
    assert!(forbidden_wire_tags.iter().any(|t| t == "\"upgrade_ready\""));

    for text in [&generated, &checked_in] {
        // Positive sentinels verify our quoted wire-tag format matches ts-rs output.
        assert!(text.contains("\"projects\""));
        assert!(text.contains("\"hello\""));
        assert!(text.contains("export type TimeoutProfile"));
        for forbidden in &forbidden_wire_tags {
            assert!(
                !text.contains(forbidden.as_str()),
                "private pre-Hello lifecycle wire tag `{forbidden}` must never enter WebView protocol.ts"
            );
        }
        for forbidden_type in [
            "PrepareUpgrade",
            "CloseOwnedResources",
            "AdoptResources",
            "ClaimResources",
            "ServerStatus",
            "UpgradeReady",
            "ResourcesClaimed",
            "ResourcesClosed",
            "ResourcesAdopted",
        ] {
            assert!(
                !text.contains(forbidden_type),
                "private pre-Hello lifecycle type `{forbidden_type}` must never enter WebView protocol.ts"
            );
        }
    }
}

#[test]
fn v1_wire_envelopes_preserve_backward_compatible_defaults_and_secret_debug_redaction() {
    assert_eq!(VERSION, 1);
    assert_eq!(MAX_FRAME, 2 * 1024 * 1024);

    // Older v1 servers omit newer capability flags and optional session fields.
    let legacy_hello: Response =
        serde_json::from_str(r#"{"kind":"hello","version":1,"server_id":"srv-1","agents":[]}"#)
            .expect("parse minimal v1 hello");
    match legacy_hello {
        Response::Hello {
            version,
            permission_settings,
            custom_agent_environment,
            side_chat_inherit_permission,
            change_preview,
            ..
        } => {
            assert_eq!(version, 1);
            assert!(!permission_settings);
            assert!(!custom_agent_environment);
            assert!(!side_chat_inherit_permission);
            assert!(!change_preview);
        }
        other => panic!("unexpected response: {other:?}"),
    }

    let legacy_session: Session = serde_json::from_str(
        r#"{"id":"s1","project_id":"p1","title":"Chat","agent":"claude","native_id":null,"status":"completed","created_at":1000}"#,
    )
    .expect("parse legacy session JSON");
    assert_eq!(legacy_session.status, Status::Completed);
    assert!(!legacy_session.status.active());
    assert!(!legacy_session.archived);
    assert!(!legacy_session.unread);
    assert!(legacy_session.effort.is_none());
    assert!(legacy_session.parent_session_id.is_none());

    // Ephemeral ProviderSnapshot and AgentEnvironment must redact values in Debug output.
    let mut env_map = std::collections::BTreeMap::new();
    env_map.insert("API_SECRET".to_owned(), "super-secret-env-val".to_owned());
    let send = Request::Send {
        session_id: "s1".into(),
        request_id: "r1".into(),
        text: "ping".into(),
        provider: Some(TurnProvider::Configured {
            provider: Some(Box::new(ProviderSnapshot {
                provider: serde_json::from_value(serde_json::json!({
                    "id": "p1",
                    "name": "Custom",
                    "protocol": ProviderProtocol::AnthropicMessages,
                    "base_url": "https://api.example.test",
                    "model": "claude-sonnet",
                    "auth": ProviderAuth::Bearer,
                    "has_credential": true
                }))
                .unwrap(),
                credential: "top-secret-bearer-token".into(),
            })),
            environment: AgentEnvironment(env_map),
        }),
        model: Some("claude-sonnet".into()),
        effort: Some(Effort::High),
        permission_mode: Some("default".into()),
    };
    let debug_repr = format!("{send:?}");
    assert!(!debug_repr.contains("top-secret-bearer-token"));
    assert!(!debug_repr.contains("super-secret-env-val"));

    let wire = serde_json::to_string(&send).expect("serialize send");
    assert!(
        !wire.contains('\n'),
        "line-framed protocol must not embed raw newlines"
    );
    let decoded: Request = serde_json::from_str(&wire).expect("deserialize send");
    assert!(matches!(
        decoded,
        Request::Send {
            effort: Some(Effort::High),
            ..
        }
    ));

    // Lifecycle pre-Hello framing roundtrip.
    let claim = lifecycle::Request::CloseOwnedResources {
        server_id: "srv-1".into(),
        owner_id: "owner-1".into(),
        resources: vec![
            lifecycle::Resource::AgentSession("s1".into()),
            lifecycle::Resource::Terminal("t1".into()),
        ],
    };
    let claim_json = serde_json::to_string(&claim).unwrap();
    let claim_back: lifecycle::Request = serde_json::from_str(&claim_json).unwrap();
    match claim_back {
        lifecycle::Request::CloseOwnedResources { resources, .. } => {
            assert_eq!(resources.len(), 2);
            assert_eq!(resources[0].id(), "s1");
            assert_eq!(resources[1].id(), "t1");
        }
        _ => panic!("expected CloseOwnedResources"),
    }

    let event = EventKind::Text { text: "ok".into() };
    let event_back: EventKind =
        serde_json::from_str(&serde_json::to_string(&event).unwrap()).unwrap();
    assert!(matches!(event_back, EventKind::Text { text } if text == "ok"));
}

#[test]
fn timeout_policy_profiles_enforce_non_inversion_invariants_and_hello_wire_compat() {
    // Omitted `timeout_profile` stays wire-identical to legacy v1 Hello frames.
    let legacy_hello = Request::Hello {
        version: VERSION,
        timeout_profile: None,
    };
    let legacy_wire = serde_json::to_string(&legacy_hello).unwrap();
    assert_eq!(legacy_wire, r#"{"method":"hello","version":1}"#);
    assert!(matches!(
        serde_json::from_str::<Request>(&legacy_wire).unwrap(),
        Request::Hello {
            version: 1,
            timeout_profile: None
        }
    ));

    let profiled_hello = Request::Hello {
        version: VERSION,
        timeout_profile: Some(TimeoutProfile::SlowDisk),
    };
    let profiled_wire = serde_json::to_string(&profiled_hello).unwrap();
    assert!(profiled_wire.contains("\"timeout_profile\":\"slow_disk\""));
    assert_eq!(rpc_tier(&profiled_hello), RpcTier::Control);

    let poll_sync = Request::PollSync {
        session_id: "s1".into(),
        after: 0.0,
        ack_session_rev: None,
        ack_prediction_id: None,
        wait_ms: Some(10_000),
    };
    assert_eq!(rpc_tier(&poll_sync), RpcTier::LongPoll { wait_ms: 10_000 });

    for profile in [
        TimeoutProfile::Standard,
        TimeoutProfile::SlowDisk,
        TimeoutProfile::HighLatency,
    ] {
        let policy = TimeoutPolicy::for_profile(profile);
        assert!(
            policy.server_fast < policy.client_fast,
            "{profile:?}: server_fast must stay below client_fast"
        );
        assert!(
            policy.server_control < policy.client_control,
            "{profile:?}: server_control must stay below client_control"
        );
        assert!(
            policy.server_heavy < policy.client_heavy,
            "{profile:?}: server_heavy must stay below client_heavy"
        );
        assert!(
            policy.snapshot_sync_max < policy.server_heavy,
            "{profile:?}: snapshot_sync_max must stay below server_heavy"
        );
        assert!(
            policy.peer_read_wait > policy.peer_lock_wait + policy.client_control,
            "{profile:?}: peer_read_wait must outlive peer_lock_wait + client_control"
        );
        assert!(
            policy.peer_mutation_wait > policy.peer_mutation_start + policy.client_control,
            "{profile:?}: peer_mutation_wait must outlive peer_mutation_start + client_control"
        );
        assert!(
            policy.client_timeout_for(&poll_sync)
                >= policy.client_fast + std::time::Duration::from_secs(10),
            "{profile:?}: LongPoll budget must cover client_fast + wait_ms"
        );
    }

    // Verify every `_SECS` environment override documented in DEVELOPMENT.md applies cleanly.
    let documented_env = std::collections::HashMap::from([
        ("CONTINUE_TIMEOUT_FAST_SECS", "14"),
        ("CONTINUE_TIMEOUT_CONTROL_SECS", "42"),
        ("CONTINUE_TIMEOUT_HEAVY_SECS", "110"),
        ("CONTINUE_SNAPSHOT_STALL_SECS", "11"),
        ("CONTINUE_SNAPSHOT_MAX_SECS", "140"),
        ("CONTINUE_SNAPSHOT_SYNC_MAX_SECS", "70"),
        ("CONTINUE_SNAPSHOT_INVENTORY_SECS", "32"),
        ("CONTINUE_SNAPSHOT_WORKERS", "5"),
    ]);
    let overridden = TimeoutPolicy::from_lookup(None, |key| {
        documented_env.get(key).map(|value| (*value).to_owned())
    });
    assert_eq!(overridden.client_fast, std::time::Duration::from_secs(14));
    assert_eq!(
        overridden.client_control,
        std::time::Duration::from_secs(42)
    );
    assert_eq!(overridden.client_heavy, std::time::Duration::from_secs(110));
    assert_eq!(
        overridden.snapshot_stall,
        std::time::Duration::from_secs(11)
    );
    assert_eq!(overridden.snapshot_max, std::time::Duration::from_secs(140));
    assert_eq!(
        overridden.snapshot_sync_max,
        std::time::Duration::from_secs(70)
    );
    assert_eq!(
        overridden.snapshot_inventory,
        std::time::Duration::from_secs(32)
    );
    assert_eq!(overridden.snapshot_workers, 5);
    assert!(overridden.server_heavy < overridden.client_heavy);
    assert!(overridden.snapshot_sync_max < overridden.server_heavy);
}
