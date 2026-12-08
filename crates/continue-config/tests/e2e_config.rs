//! Standalone `continue-config` E2E: offline Provider CRUD, schema migration, OS file locks, and ENV guards.
use continue_config::{ProviderStore, validate_agent_environment};
use continue_protocol::{
    AgentEnvironment, ProviderAuth, ProviderDraft, ProviderProtocol, Response, TurnProvider,
};
use std::{collections::BTreeMap, sync::Arc};

fn sample_draft(id: Option<&str>, secret: Option<&str>) -> ProviderDraft {
    ProviderDraft {
        id: id.map(str::to_owned),
        name: "Anthropic Gateway".into(),
        protocol: ProviderProtocol::AnthropicMessages,
        base_url: "https://gateway.example.test".into(),
        model: "claude-sonnet-4-5".into(),
        models: vec!["claude-opus-4-6".into()],
        models_1m: vec!["claude-sonnet-4-5".into()],
        model_labels: BTreeMap::new(),
        auth: ProviderAuth::ApiKey,
        credential: secret.map(str::to_owned),
    }
}

#[test]
fn offline_provider_lifecycle_isolates_hosts_preserves_fingerprints_and_migrates_v1() {
    let legacy_dir = tempfile::tempdir().unwrap();
    let legacy_private =
        latte_work_platform::fs::PrivateDir::prepare(&legacy_dir.path().join("legacy")).unwrap();
    let legacy_file = legacy_private.path().join("legacy-providers.json");
    std::fs::write(
        &legacy_file,
        serde_json::json!({
            "schema": 1,
            "active_id": "legacy-p1",
            "providers": [{
                "metadata": {
                    "id": "legacy-p1",
                    "name": "Legacy Claude",
                    "protocol": "anthropic_messages",
                    "base_url": "https://legacy.example.test",
                    "model": "claude-3-7-sonnet",
                    "auth": "bearer",
                    "has_credential": true
                },
                "credential": "legacy-secret-value"
            }]
        })
        .to_string(),
    )
    .unwrap();

    let app_dir = tempfile::tempdir().unwrap();
    let mut store = ProviderStore::open(app_dir.path(), Some(&legacy_file)).unwrap();

    // Legacy file remains untouched while local Claude binding is migrated to schema 2.
    let legacy_raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&legacy_file).unwrap()).unwrap();
    assert_eq!(legacy_raw["schema"], 1);
    let snap = store
        .snapshot_for_host("local", "claude")
        .unwrap()
        .expect("migrated local claude binding");
    assert_eq!(snap.provider.id, "legacy-p1");
    assert_eq!(snap.credential, "legacy-secret-value");
    assert!(
        store
            .snapshot_for_host("devbox", "claude")
            .unwrap()
            .is_none()
    );

    // Create a new provider and bind it only to remote host `devbox` for `codex` fails protocol validation
    // at server/UI level, while store itself isolates host associations cleanly.
    let saved = store
        .save(sample_draft(None, Some("sk-private-key-1")))
        .unwrap();
    let created_id = match saved {
        Response::Providers { providers, .. } => {
            let serialized = serde_json::to_string(&providers).unwrap();
            assert!(!serialized.contains("sk-private-key-1"));
            assert!(!serialized.contains("legacy-secret-value"));
            providers
                .iter()
                .find(|p| p.name == "Anthropic Gateway")
                .unwrap()
                .id
                .clone()
        }
        other => panic!("unexpected response: {other:?}"),
    };

    store
        .bind("devbox", "claude", Some(created_id.clone()))
        .unwrap();

    // Without custom ENV overrides, launch_for_host preserves TurnProvider::Snapshot / Cli variants.
    assert!(matches!(
        store.launch_for_host("devbox", "claude").unwrap(),
        TurnProvider::Snapshot(_)
    ));
    assert!(matches!(
        store.launch_for_host("devbox", "codex").unwrap(),
        TurnProvider::Cli
    ));

    // Reject CONTINUE_* and host-identity environment overrides; admit valid POSIX overrides.
    let mut forbidden = BTreeMap::new();
    forbidden.insert("CONTINUE_CLAUDE".into(), "/tmp/evil".into());
    assert!(validate_agent_environment(&AgentEnvironment(forbidden)).is_err());

    let mut allowed = BTreeMap::new();
    allowed.insert("CUSTOM_PROXY_REGION".into(), "ap-east-1".into());
    store
        .save_environment("devbox", "claude", AgentEnvironment(allowed))
        .unwrap();
    assert!(matches!(
        store.launch_for_host("devbox", "claude").unwrap(),
        TurnProvider::Configured {
            provider: Some(_),
            ..
        }
    ));

    // Forgetting a remote host clears both bindings and environments without touching local.
    store.forget_host("devbox").unwrap();
    assert!(
        store
            .snapshot_for_host("devbox", "claude")
            .unwrap()
            .is_none()
    );
    assert!(store.environments_for_host("devbox").unwrap().is_empty());
    assert!(
        store
            .snapshot_for_host("local", "claude")
            .unwrap()
            .is_some()
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(app_dir.path().join("providers.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn concurrent_store_transactions_serialize_via_os_file_lock_without_lost_updates() {
    let dir = Arc::new(tempfile::tempdir().unwrap());
    let mut handles = Vec::new();
    for index in 0..6 {
        let dir = dir.clone();
        handles.push(std::thread::spawn(move || {
            let mut store = ProviderStore::open(dir.path(), None).unwrap();
            let mut draft = sample_draft(None, Some(&format!("secret-{index}")));
            draft.name = format!("Gateway-{index}");
            let saved = store.save(draft).unwrap();
            let id = match saved {
                Response::Providers { providers, .. } => {
                    providers
                        .into_iter()
                        .find(|p| p.name == format!("Gateway-{index}"))
                        .unwrap()
                        .id
                }
                other => panic!("unexpected save response: {other:?}"),
            };
            store
                .bind(&format!("host-{index}"), "claude", Some(id))
                .unwrap();
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    let store = ProviderStore::open(dir.path(), None).unwrap();
    match store.list() {
        Response::Providers {
            providers,
            bindings,
        } => {
            assert_eq!(providers.len(), 6);
            assert_eq!(bindings.len(), 6);
        }
        other => panic!("unexpected list response: {other:?}"),
    }
}

#[test]
fn legacy_continue_env_on_one_host_never_blocks_provider_management_on_other_hosts() {
    let dir = tempfile::tempdir().unwrap();
    // Simulate a providers.json persisted before `CONTINUE_*` became reserved.
    #[cfg(windows)]
    let store_dir =
        latte_work_platform::fs::PrivateDir::prepare(&dir.path().join("private-providers"))
            .unwrap();
    #[cfg(not(windows))]
    let store_dir = latte_work_platform::fs::PrivateDir::prepare(dir.path()).unwrap();
    std::fs::write(
        store_dir.path().join("providers.json"),
        serde_json::json!({
            "schema": 2,
            "bindings": {},
            "host_bindings": {},
            "agent_environments": {
                "devbox": {
                    "claude": {
                        "CONTINUE_LEGACY_FLAG": "1",
                        "KEEP_ME": "yes"
                    }
                }
            },
            "providers": []
        })
        .to_string(),
    )
    .unwrap();

    // Opening the store and managing unrelated hosts must succeed.
    let mut store = ProviderStore::open(dir.path(), None).unwrap();
    let saved = store.save(sample_draft(None, Some("sk-ok"))).unwrap();
    let id = match saved {
        Response::Providers { providers, .. } => providers[0].id.clone(),
        other => panic!("unexpected response: {other:?}"),
    };
    store.bind("local", "claude", Some(id)).unwrap();
    assert!(matches!(
        store.launch_for_host("local", "claude").unwrap(),
        TurnProvider::Snapshot(_)
    ));

    // The legacy entry remains inspectable so the user can clean it up, while launching
    // that specific host/agent fails explicitly instead of injecting CONTINUE_*.
    let devbox_envs = store.environments_for_host("devbox").unwrap();
    assert_eq!(
        devbox_envs["claude"]
            .0
            .get("CONTINUE_LEGACY_FLAG")
            .map(String::as_str),
        Some("1")
    );
    assert!(store.launch_for_host("devbox", "claude").is_err());

    // Saving a cleaned environment removes the blocker and restores launches on devbox.
    let mut cleaned = BTreeMap::new();
    cleaned.insert("KEEP_ME".into(), "yes".into());
    store
        .save_environment("devbox", "claude", AgentEnvironment(cleaned))
        .unwrap();
    assert!(matches!(
        store.launch_for_host("devbox", "claude").unwrap(),
        TurnProvider::Configured { .. }
    ));
}
