use super::*;
use continue_protocol::{ProviderAuth, ProviderProtocol};
#[test]
fn agent_environment_is_private_persistent_and_isolated_by_host_and_agent() {
    let dir = tempfile::tempdir().unwrap();
    let environment = AgentEnvironment(BTreeMap::from([
        ("HTTPS_PROXY".into(), "http://proxy.test:7890".into()),
        ("TEST_SECRET".into(), "fixture-environment-secret".into()),
        ("EMPTY".into(), String::new()),
    ]));
    let mut store = ProviderStore::open(dir.path(), None).unwrap();
    assert!(matches!(
        store.launch_for_host("devbox", "codex").unwrap(),
        TurnProvider::Cli
    ));
    store
        .save_environment("devbox", "codex", environment.clone())
        .unwrap();
    let id = save(&mut store, draft("Preserved"));
    store.bind("devbox", "codex", Some(id.clone())).unwrap();
    assert!(
        !serde_json::to_string(&store.list())
            .unwrap()
            .contains("proxy.test")
    );
    assert!(
        !format!("{:?}", store.launch_for_host("devbox", "codex").unwrap())
            .contains("fixture-environment-secret")
    );
    drop(store);
    let mut store = ProviderStore::open(dir.path(), None).unwrap();
    assert_eq!(
        store.environments_for_host("devbox").unwrap()["codex"],
        environment
    );
    assert!(store.environments_for_host("local").unwrap().is_empty());
    assert!(matches!(
        store.launch_for_host("devbox", "claude").unwrap(),
        TurnProvider::Cli
    ));
    assert!(matches!(
        store.launch_for_host("other", "codex").unwrap(),
        TurnProvider::Cli
    ));
    assert!(matches!(
        store.launch_for_host("devbox", "codex").unwrap(),
        TurnProvider::Configured {
            provider: Some(_),
            ..
        }
    ));
    let before = std::fs::read(config_path(dir.path())).unwrap();
    for invalid in [
        AgentEnvironment(BTreeMap::from([("BAD-NAME".into(), "hidden".into())])),
        AgentEnvironment(BTreeMap::from([("HOME".into(), "/other".into())])),
        AgentEnvironment(BTreeMap::from([("CONTINUE_CODEX".into(), "other".into())])),
        AgentEnvironment(BTreeMap::from([("TOKEN".into(), "nul\0value".into())])),
        AgentEnvironment(BTreeMap::from([("TOKEN".into(), "x".repeat(8193))])),
        AgentEnvironment((0..65).map(|i| (format!("V_{i}"), String::new())).collect()),
        AgentEnvironment(
            (0..5)
                .map(|i| (format!("V_{i}"), "x".repeat(8192)))
                .collect(),
        ),
    ] {
        assert!(store.save_environment("devbox", "codex", invalid).is_err());
        assert_eq!(before, std::fs::read(config_path(dir.path())).unwrap());
    }
    store
        .save_environment("devbox", "codex", AgentEnvironment::default())
        .unwrap();
    assert!(matches!(
        store.launch_for_host("devbox", "codex").unwrap(),
        TurnProvider::Snapshot(_)
    ));
    assert_eq!(
        store
            .snapshot_for_host("devbox", "codex")
            .unwrap()
            .unwrap()
            .provider
            .id,
        id
    );
    store
        .save_environment("devbox", "codex", environment)
        .unwrap();
    store.forget_host("devbox").unwrap();
    assert!(store.environments_for_host("devbox").unwrap().is_empty());
}
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
fn config_path(directory: &Path) -> PathBuf {
    #[cfg(windows)]
    let directory = directory.join("private-providers");
    directory.join("providers.json")
}
fn draft(name: &str) -> ProviderDraft {
    ProviderDraft {
        models_1m: Default::default(),
        id: None,
        name: name.into(),
        protocol: ProviderProtocol::AnthropicMessages,
        base_url: "https://example.test".into(),
        model: "first".into(),
        models: vec![],
        model_labels: Default::default(),
        auth: ProviderAuth::ApiKey,
        credential: Some("fixture-private-key".into()),
    }
}
fn save(store: &mut ProviderStore, draft: ProviderDraft) -> String {
    let Response::Providers { providers, .. } = store.save(draft).unwrap() else {
        panic!()
    };
    providers.last().unwrap().id.clone()
}
#[test]
fn per_model_1m_capabilities_survive_restart_and_remote_snapshots_without_enabling_by_default() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = ProviderStore::open(directory.path(), None).unwrap();
    let mut value = draft("Context modes");
    value.models = vec!["other".into()];
    let id = save(&mut store, value.clone());
    store.bind("devbox", "claude", Some(id.clone())).unwrap();
    let old = store
        .snapshot_for_host("devbox", "claude")
        .unwrap()
        .unwrap();
    assert!(old.provider.models_1m.is_empty());
    assert!(
        !serde_json::to_string(&old.provider)
            .unwrap()
            .contains("models_1m")
    );
    value.id = Some(id.clone());
    value.credential = None;
    value.models_1m = vec!["first".into()];
    store.save(value.clone()).unwrap();
    drop(store);
    let mut store = ProviderStore::open(directory.path(), None).unwrap();
    let snapshot = store
        .snapshot_for_host("devbox", "claude")
        .unwrap()
        .unwrap();
    assert_eq!(snapshot.provider.models_1m, ["first"]);
    assert_eq!(snapshot.provider.models, ["other"]);
    assert_eq!(snapshot.provider.model, "first");
    assert_eq!(snapshot.credential, old.credential);
    assert_ne!(snapshot.provider.revision, old.provider.revision);
    let before = std::fs::read(config_path(directory.path())).unwrap();
    for invalid in [vec!["missing".into()], vec!["first[1m]".into()]] {
        value.models_1m = invalid;
        assert!(store.save(value.clone()).is_err());
        assert_eq!(
            before,
            std::fs::read(config_path(directory.path())).unwrap()
        );
    }
    value.models_1m = vec!["first".into()];
    value.protocol = ProviderProtocol::OpenaiChat;
    assert!(store.save(value.clone()).is_err());
    value.protocol = ProviderProtocol::AnthropicMessages;
    value.models_1m.clear();
    store.save(value).unwrap();
    assert!(
        store
            .snapshot_for_host("devbox", "claude")
            .unwrap()
            .unwrap()
            .provider
            .models_1m
            .is_empty()
    );
}
#[test]
fn offline_catalog_and_host_choices_survive_restart_without_credentials_in_responses() {
    let directory = tempfile::tempdir().unwrap();
    let id;
    {
        let mut store = ProviderStore::open(directory.path(), None).unwrap();
        id = save(&mut store, draft("Team"));
        // App configuration is independent even of future/unknown Agent registries.
        store
            .bind("devbox", "future-agent", Some(id.clone()))
            .unwrap();
        store.bind("local", "claude", Some(id.clone())).unwrap();
        assert!(
            store
                .snapshot_for_host("other", "claude")
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .snapshot_for_host("devbox", "claude")
                .unwrap()
                .is_none()
        );
        assert!(
            !serde_json::to_string(&store.list())
                .unwrap()
                .contains("fixture-private-key")
        );
        let before = std::fs::read(config_path(directory.path())).unwrap();
        let mut edit = draft("Changed");
        edit.id = Some(id.clone());
        edit.protocol = ProviderProtocol::OpenaiChat;
        assert!(store.save(edit).is_err());
        assert_eq!(
            before,
            std::fs::read(config_path(directory.path())).unwrap()
        );
    }
    let mut store = ProviderStore::open(directory.path(), None).unwrap();
    let mut edit = draft("Changed");
    edit.id = Some(id.clone());
    edit.model = "second".into();
    edit.credential = None;
    store.save(edit).unwrap();
    let remote = store
        .snapshot_for_host("devbox", "future-agent")
        .unwrap()
        .unwrap();
    assert_eq!(remote.credential, "fixture-private-key");
    assert_eq!(remote.provider.model, "second");
    store.bind("local", "claude", None).unwrap();
    assert!(
        store
            .snapshot_for_host("local", "claude")
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .snapshot_for_host("devbox", "future-agent")
            .unwrap()
            .is_some()
    );
    store.forget_host("devbox").unwrap();
    store.delete(&id).unwrap();
    // CRUD supports all protocols with no installed/running Agent.
    for protocol in [
        ProviderProtocol::AnthropicMessages,
        ProviderProtocol::OpenaiChat,
        ProviderProtocol::OpenaiResponses,
    ] {
        let mut value = draft("Unbound");
        value.protocol = protocol;
        save(&mut store, value);
    }
    #[cfg(unix)]
    assert_eq!(
        std::fs::metadata(config_path(directory.path()))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}
#[test]
fn migration_is_read_only_once_and_preserves_local_remote_associations() {
    for schema in [1, 2] {
        let legacy = tempfile::tempdir().unwrap();
        let app = tempfile::tempdir().unwrap();
        let id;
        {
            let mut old = ProviderStore::open(legacy.path(), None).unwrap();
            id = save(&mut old, draft("Legacy"));
            old.bind("local", "claude", Some(id.clone())).unwrap();
            old.bind("devbox", "claude", Some(id.clone())).unwrap();
        }
        let path = config_path(legacy.path());
        if schema == 1 {
            let mut value: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            value["schema"] = 1.into();
            value["active_id"] = id.clone().into();
            value["bindings"] = serde_json::json!({});
            value["providers"][0]["metadata"]["revision"] = "".into();
            std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        }
        let before = std::fs::read(&path).unwrap();
        {
            let store = ProviderStore::open(app.path(), Some(&path)).unwrap();
            for host in ["local", "devbox"] {
                let snapshot = store.snapshot_for_host(host, "claude").unwrap().unwrap();
                assert_eq!(snapshot.provider.id, id);
                assert_eq!(snapshot.credential, "fixture-private-key");
                assert!(!snapshot.provider.revision.is_empty());
            }
        }
        assert_eq!(before, std::fs::read(&path).unwrap());
        std::fs::write(&path, "invalid now").unwrap();
        let store = ProviderStore::open(app.path(), Some(&path)).unwrap();
        assert!(
            store
                .snapshot_for_host("devbox", "claude")
                .unwrap()
                .is_some()
        );
    }
}
#[test]
fn schema_one_incompatible_or_missing_selection_keeps_native_defaults() {
    for protocol in [
        ProviderProtocol::OpenaiChat,
        ProviderProtocol::OpenaiResponses,
    ] {
        for missing in [false, true] {
            let legacy = tempfile::tempdir().unwrap();
            let app = tempfile::tempdir().unwrap();
            let id = {
                let mut old = ProviderStore::open(legacy.path(), None).unwrap();
                let mut provider = draft("Legacy OpenAI");
                provider.protocol = protocol.clone();
                save(&mut old, provider)
            };
            let path = config_path(legacy.path());
            let mut value: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            value["schema"] = 1.into();
            value["active_id"] = if missing { "missing" } else { &id }.into();
            let before = serde_json::to_vec(&value).unwrap();
            std::fs::write(&path, &before).unwrap();
            for _ in 0..2 {
                let store = ProviderStore::open(app.path(), Some(&path)).unwrap();
                for host in ["local", "devbox"] {
                    assert!(store.snapshot_for_host(host, "claude").unwrap().is_none());
                }
                assert!(
                    matches!(store.list(), Response::Providers { providers, bindings }
                    if providers.len() == 1 && providers[0].id == id && bindings.is_empty())
                );
                assert_eq!(store.config.providers[0].credential, "fixture-private-key");
            }
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
    }
}
#[test]
fn invalid_or_oversized_migration_cannot_replace_configuration() {
    let legacy = tempfile::tempdir().unwrap();
    let app = tempfile::tempdir().unwrap();
    let path = {
        let store = ProviderStore::open(legacy.path(), None).unwrap();
        store.path.clone()
    };
    for bytes in [
        b"{secret-invalid-json".to_vec(),
        vec![b' '; MAX_CONFIG as usize + 1],
    ] {
        std::fs::write(&path, &bytes).unwrap();
        let error = ProviderStore::open(app.path(), Some(&path))
            .err()
            .unwrap()
            .to_string();
        assert!(!error.contains("secret"));
        assert!(!config_path(app.path()).exists());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
}
#[test]
fn concurrent_app_transactions_reload_before_writing() {
    let directory = tempfile::tempdir().unwrap();
    let threads: Vec<_> = (0..8)
        .map(|i| {
            let path = directory.path().to_owned();
            std::thread::spawn(move || {
                let mut store = ProviderStore::open(&path, None).unwrap();
                save(&mut store, draft(&format!("Provider {i}")));
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    let store = ProviderStore::open(directory.path(), None).unwrap();
    assert!(matches!(store.list(), Response::Providers { providers, .. } if providers.len() == 8));
}
#[cfg(unix)]
#[test]
fn symlinked_app_or_legacy_config_is_rejected() {
    let target = tempfile::tempdir().unwrap();
    let app = tempfile::tempdir().unwrap();
    let private = target.path().join("private");
    std::fs::write(&private, "unchanged").unwrap();
    let link = config_path(app.path());
    std::os::unix::fs::symlink(&private, &link).unwrap();
    assert!(ProviderStore::open(app.path(), None).is_err());
    assert_eq!(std::fs::read_to_string(private).unwrap(), "unchanged");
}

#[test]
fn no_auth_clears_credentials_and_survives_reload() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = ProviderStore::open(directory.path(), None).unwrap();
    let id = save(&mut store, draft("Team"));
    let mut edit = draft("Team");
    edit.id = Some(id);
    edit.auth = ProviderAuth::None;
    edit.credential = None;
    let response = store.save(edit).unwrap();
    let Response::Providers { providers, .. } = response else {
        panic!()
    };
    assert!(!providers[0].has_credential);
    assert_eq!(providers[0].auth, ProviderAuth::None);
    let contents = std::fs::read_to_string(config_path(directory.path())).unwrap();
    assert!(!contents.contains("fixture-private-key"));
    drop(store);
    assert!(ProviderStore::open(directory.path(), None).is_ok());
}

#[test]
fn model_labels_survive_reload_and_discovery_cannot_reuse_secret_at_new_url() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = ProviderStore::open(directory.path(), None).unwrap();
    let mut value = draft("Named");
    value.model_labels.insert("first".into(), "Friendly".into());
    let id = save(&mut store, value.clone());
    drop(store);
    let store = ProviderStore::open(directory.path(), None).unwrap();
    let Response::Providers { providers, .. } = store.list() else {
        panic!()
    };
    assert_eq!(providers[0].model_labels["first"], "Friendly");
    value.id = Some(id);
    value.credential = None;
    assert!(store.model_endpoint(value.clone()).is_ok());
    value.base_url = "https://other.test".into();
    assert!(store.model_endpoint(value).is_err());
}

#[test]
fn deleting_provider_removes_only_its_bindings_and_persists() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = ProviderStore::open(directory.path(), None).unwrap();
    let removed = save(&mut store, draft("Remove"));
    let kept = save(&mut store, draft("Keep"));
    store
        .bind("local", "claude", Some(removed.clone()))
        .unwrap();
    store
        .bind("devbox", "claude", Some(removed.clone()))
        .unwrap();
    store.bind("devbox", "other", Some(kept.clone())).unwrap();
    store.delete(&removed).unwrap();
    drop(store);
    let store = ProviderStore::open(directory.path(), None).unwrap();
    assert!(
        store
            .snapshot_for_host("local", "claude")
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .snapshot_for_host("devbox", "claude")
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store
            .snapshot_for_host("devbox", "other")
            .unwrap()
            .unwrap()
            .provider
            .id,
        kept
    );
    assert!(
        !std::fs::read_to_string(config_path(directory.path()))
            .unwrap()
            .contains(&removed)
    );
}

#[cfg(windows)]
#[path = "tests/windows.rs"]
mod windows;

#[cfg(unix)]
#[test]
fn unix_existing_permissions_and_atomic_replacements_keep_the_original_contract() {
    let app = tempfile::tempdir().unwrap();
    let path = config_path(app.path());
    {
        let mut store = ProviderStore::open(app.path(), None).unwrap();
        save(&mut store, draft("Original"));
    }
    std::fs::set_permissions(app.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let mut store = ProviderStore::open(app.path(), None).unwrap();
    assert_eq!(
        std::fs::metadata(app.path()).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(store.config.providers[0].credential, "fixture-private-key");
    save(&mut store, draft("Replacement"));
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let temp = store.directory.tempfile("permission-", ".json").unwrap();
    assert_eq!(
        temp.as_file().metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn selected_host_environment_policy_keeps_portable_persistence_and_rejects_windows_aliases() {
    use continue_protocol::PathSyntax;
    let directory = tempfile::tempdir().unwrap();
    let mut store = ProviderStore::open(directory.path(), None).unwrap();
    let unix = AgentEnvironment(BTreeMap::from([
        ("home".into(), "/unix-custom".into()),
        ("PATH".into(), "one".into()),
        ("Path".into(), "two".into()),
    ]));
    store
        .save_environment_for("unix-remote", "codex", unix.clone(), PathSyntax::Posix)
        .unwrap();
    let before = std::fs::read(config_path(directory.path())).unwrap();
    assert!(
        store
            .save_environment_for("windows-remote", "codex", unix.clone(), PathSyntax::Windows)
            .is_err()
    );
    assert_eq!(
        std::fs::read(config_path(directory.path())).unwrap(),
        before
    );
    drop(store);
    assert_eq!(
        ProviderStore::open(directory.path(), None)
            .unwrap()
            .environments_for_host("unix-remote")
            .unwrap()["codex"],
        unix
    );
}

#[test]
fn provider_view_releases_os_lock_immediately_for_subsequent_opens_and_writes() {
    let directory = tempfile::tempdir().unwrap();
    let mut initial = ProviderStore::open(directory.path(), None).unwrap();
    let id = save(&mut initial, draft("Cached"));
    initial.bind("local", "claude", Some(id.clone())).unwrap();
    let view = initial.into_view();

    // Holding `ProviderView` in memory must not hold `providers.lock`: another
    // `ProviderStore::open` in the same process (or another window) succeeds immediately.
    let mut second = ProviderStore::open(directory.path(), None).unwrap();
    let second_id = save(&mut second, draft("Second"));
    drop(second);

    assert_eq!(
        view.snapshot_for_host("local", "claude")
            .unwrap()
            .unwrap()
            .provider
            .id,
        id
    );
    let refreshed = crate::ProviderView::open(directory.path(), None).unwrap();
    let Response::Providers { providers, .. } = refreshed.list() else {
        panic!()
    };
    assert!(providers.iter().any(|p| p.id == second_id));
}

#[test]
fn launch_for_host_selection_decouples_explicit_provider_and_cli_from_default_binding() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = ProviderStore::open(directory.path(), None).unwrap();
    let default_id = save(&mut store, draft("Default Relay"));
    let alt_id = save(&mut store, draft("Alt Gateway"));
    store
        .bind("devbox", "claude", Some(default_id.clone()))
        .unwrap();

    // Omitted selection uses the Environment's Default Provider.
    match store
        .launch_for_host_selection("devbox", "claude", None, None)
        .unwrap()
    {
        TurnProvider::Snapshot(s) => assert_eq!(s.provider.id, default_id),
        other => panic!("expected default provider snapshot, got {other:?}"),
    }

    // Explicit CLI selection bypasses the Default Provider while keeping custom ENV.
    assert!(matches!(
        store
            .launch_for_host_selection("devbox", "claude", Some(&ProviderSelection::Cli), None,)
            .unwrap(),
        TurnProvider::Cli
    ));
    store
        .save_environment(
            "devbox",
            "claude",
            AgentEnvironment(BTreeMap::from([(
                "HTTP_PROXY".into(),
                "http://127.0.0.1:7890".into(),
            )])),
        )
        .unwrap();
    match store
        .launch_for_host_selection("devbox", "claude", Some(&ProviderSelection::Cli), None)
        .unwrap()
    {
        TurnProvider::Configured {
            provider,
            environment,
        } => {
            assert!(provider.is_none());
            assert_eq!(environment.0["HTTP_PROXY"], "http://127.0.0.1:7890");
        }
        other => panic!("expected configured CLI with env, got {other:?}"),
    }

    // Remote hosts cannot receive `alt_id`'s credentials until the user explicitly authorizes
    // `alt_id` on that host (and per-session requests must also match the local session record).
    let unauthorized_err = store
        .launch_for_host_selection(
            "devbox",
            "claude",
            Some(&ProviderSelection::Provider {
                provider_id: alt_id.clone(),
            }),
            Some("Alt Gateway"),
        )
        .unwrap_err()
        .to_string();
    assert!(unauthorized_err.contains("未获授权"));

    store.authorize_host_provider("devbox", &alt_id).unwrap();

    // Explicit Provider selection chooses `alt_id` without mutating the Default Provider.
    match store
        .launch_for_host_selection(
            "devbox",
            "claude",
            Some(&ProviderSelection::Provider {
                provider_id: alt_id.clone(),
            }),
            Some("Alt Gateway"),
        )
        .unwrap()
    {
        TurnProvider::Configured {
            provider: Some(s),
            environment,
        } => {
            assert_eq!(s.provider.id, alt_id);
            assert_eq!(environment.0["HTTP_PROXY"], "http://127.0.0.1:7890");
        }
        other => panic!("expected configured alt provider, got {other:?}"),
    }

    // Session-scoped resolution rejects unrecorded or mismatched remote sessions even when the
    // Provider was authorized for another session on the same SSH host.
    let unrecorded_session_err = store
        .launch_for_host_session(
            "devbox",
            Some("s-unrecorded"),
            "claude",
            Some(&ProviderSelection::Provider {
                provider_id: alt_id.clone(),
            }),
            Some("Alt Gateway"),
        )
        .unwrap_err()
        .to_string();
    assert!(unrecorded_session_err.contains("未在本地授权"));

    store
        .record_host_session_provider(
            "devbox",
            "s-alt",
            ProviderSelection::Provider {
                provider_id: alt_id.clone(),
            },
        )
        .unwrap();
    store
        .record_host_session_provider("devbox", "s-cli", ProviderSelection::Cli)
        .unwrap();

    // Attempting to hijack a CLI-locked session by echoing `alt_id`, `default_id`, or `None` fails closed.
    for spoofed in [
        Some(ProviderSelection::Provider {
            provider_id: alt_id.clone(),
        }),
        Some(ProviderSelection::Provider {
            provider_id: default_id.clone(),
        }),
        None,
    ] {
        let spoof_err = store
            .launch_for_host_session("devbox", Some("s-cli"), "claude", spoofed.as_ref(), None)
            .unwrap_err()
            .to_string();
        assert!(spoof_err.contains("不一致"));
    }

    // Another SSH host that was never authorized for `default_id` or `alt_id` gets zero credentials.
    assert!(
        store
            .launch_for_host_session(
                "untrusted-ssh",
                Some("s-alt"),
                "claude",
                Some(&ProviderSelection::Provider {
                    provider_id: default_id.clone(),
                }),
                None,
            )
            .is_err()
    );

    // Deleting a session-locked Provider fails closed instead of silently falling back to default/CLI.
    store.delete(&alt_id).unwrap();
    drop(store);
    let store = ProviderStore::open(directory.path(), None).unwrap();
    let err = store
        .launch_for_host_session(
            "devbox",
            Some("s-alt"),
            "claude",
            Some(&ProviderSelection::Provider {
                provider_id: alt_id,
            }),
            Some("Alt Gateway"),
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("Alt Gateway"));
}

#[test]
fn ssh_session_grants_persist_beyond_1024_sessions_without_eviction_and_migrate_legacy_inline_map()
{
    let directory = tempfile::tempdir().unwrap();
    let mut store = ProviderStore::open(directory.path(), None).unwrap();
    let relay_id = save(&mut store, draft("Relay Persistent"));
    store
        .authorize_host_provider("devbox", &relay_id)
        .expect("authorize devbox for Relay Persistent");

    // Record 1,100 SSH sessions on the same host (exceeding the former 1,024 cap) and verify
    // neither the earliest session (`s-0`) nor later sessions are ever evicted.
    for idx in 0..1_100 {
        let selection = if idx % 5 == 1 {
            ProviderSelection::Cli
        } else {
            ProviderSelection::Provider {
                provider_id: relay_id.clone(),
            }
        };
        store
            .record_host_session_provider("devbox", &format!("s-{idx}"), selection)
            .unwrap();
    }
    drop(store);

    let providers_raw = std::fs::read_to_string(config_path(directory.path())).unwrap();
    assert!(
        !providers_raw.contains("host_session_providers"),
        "session grants must live in dedicated host-session-providers.json rather than bloating providers.json"
    );
    let grants_path = config_path(directory.path()).with_file_name(SESSION_GRANTS_FILE);
    assert!(grants_path.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&grants_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    let reopened = ProviderStore::open(directory.path(), None).unwrap();
    for idx in [0usize, 2, 512, 1_024, 1_099] {
        let sid = format!("s-{idx}");
        let resolved = reopened
            .launch_for_host_session(
                "devbox",
                Some(&sid),
                "claude",
                Some(&ProviderSelection::Provider {
                    provider_id: relay_id.clone(),
                }),
                Some("Relay Persistent"),
            )
            .unwrap_or_else(|e| panic!("expected session {sid} to retain grant, got {e}"));
        match resolved {
            TurnProvider::Snapshot(snap) => assert_eq!(snap.provider.id, relay_id),
            other => panic!("expected Relay Persistent snapshot for {sid}, got {other:?}"),
        }
    }
    // `s-1` (CLI-locked) also survived past 1,100 sessions and rejects spoofing `relay_id`.
    let cli_spoof_err = reopened
        .launch_for_host_session(
            "devbox",
            Some("s-1"),
            "claude",
            Some(&ProviderSelection::Provider {
                provider_id: relay_id.clone(),
            }),
            None,
        )
        .unwrap_err()
        .to_string();
    assert!(cli_spoof_err.contains("不一致"));
    drop(reopened);

    // Verify legacy inline `host_session_providers` inside `providers.json` — even when exceeding
    // the 128 KiB `MAX_CONFIG` limit from intermediate builds — migrates cleanly into
    // `host-session-providers.json` and shrinks `providers.json` back within `MAX_CONFIG`.
    std::fs::remove_file(&grants_path).unwrap();
    let mut legacy_json: serde_json::Value = serde_json::from_str(&providers_raw).unwrap();
    let legacy_entries: Vec<serde_json::Value> = (0..1_500)
        .map(|idx| {
            serde_json::json!({
                "session_id": format!("s-legacy-oversized-session-{idx:04}"),
                "selection": { "mode": "provider", "provider_id": relay_id }
            })
        })
        .collect();
    legacy_json["host_session_providers"] = serde_json::json!({
        "devbox": legacy_entries
    });
    let oversized_legacy_bytes = serde_json::to_vec_pretty(&legacy_json).unwrap();
    assert!(
        oversized_legacy_bytes.len() as u64 > MAX_CONFIG,
        "fixture must exceed 128 KiB MAX_CONFIG, got {} bytes",
        oversized_legacy_bytes.len()
    );
    let providers_path = config_path(directory.path());
    std::fs::write(&providers_path, &oversized_legacy_bytes).unwrap();

    let migrated_view = ProviderView::open(directory.path(), None).unwrap();
    assert!(grants_path.is_file());
    assert!(
        std::fs::metadata(&providers_path).unwrap().len() <= MAX_CONFIG,
        "migrated providers.json must shrink back under MAX_CONFIG"
    );
    assert!(
        !std::fs::read_to_string(&providers_path)
            .unwrap()
            .contains("host_session_providers")
    );
    for idx in [0usize, 750, 1_499] {
        assert_eq!(
            migrated_view
                .session_provider("devbox", &format!("s-legacy-oversized-session-{idx:04}")),
            Some(&ProviderSelection::Provider {
                provider_id: relay_id.clone(),
            })
        );
    }

    // Plain `providers.json` > 128 KiB without legacy inline session grants must still fail closed.
    let mut padded = std::fs::read(&providers_path).unwrap();
    padded.resize(MAX_CONFIG as usize + 128, b' ');
    std::fs::write(&providers_path, &padded).unwrap();
    let oversized_err = ProviderStore::open(directory.path(), None)
        .err()
        .expect("oversized plain providers.json must be rejected")
        .to_string();
    assert!(oversized_err.contains("超出大小限制"));
}
