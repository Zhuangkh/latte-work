//! The native App owns provider configuration; never route management through a host.
use crate::Connections;
use latte_work_config::{ProviderStore, ProviderView};
use latte_work_protocol::{Request, Response};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::{
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};
use tauri::State;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProvidersFileStamp {
    exists: bool,
    len: u64,
    modified_nanos: u128,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(windows)]
    volume: u64,
    #[cfg(windows)]
    file_id: [u8; 16],
}

impl ProvidersFileStamp {
    fn absent() -> Self {
        Self {
            exists: false,
            len: 0,
            modified_nanos: 0,
            #[cfg(unix)]
            dev: 0,
            #[cfg(unix)]
            ino: 0,
            #[cfg(windows)]
            volume: 0,
            #[cfg(windows)]
            file_id: [0; 16],
        }
    }
}

struct CachedProviderView {
    directory: PathBuf,
    stamp: ProvidersFileStamp,
    view: ProviderView,
}

#[derive(Default)]
struct ProviderCacheState {
    generation: u64,
    entry: Option<CachedProviderView>,
}

static PROVIDER_CACHE: OnceLock<Mutex<ProviderCacheState>> = OnceLock::new();

fn provider_cache() -> &'static Mutex<ProviderCacheState> {
    PROVIDER_CACHE.get_or_init(|| Mutex::new(ProviderCacheState::default()))
}

fn providers_file_path(directory: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        directory.join("private-providers").join("providers.json")
    }
    #[cfg(not(windows))]
    {
        directory.join("providers.json")
    }
}

/// Fingerprints `providers.json` exclusively so sibling activity in `config/`
/// (such as `pending-resources/`, `browser-downloads.json`, or `hosts.json`)
/// never triggers spurious reloads, while atomic temp-file replacements are
/// detected immediately even within the same timestamp tick via inode/file-id change.
fn compute_providers_stamp(directory: &Path) -> ProvidersFileStamp {
    let path = providers_file_path(directory);
    let Ok(meta) = path.symlink_metadata() else {
        return ProvidersFileStamp::absent();
    };
    if !meta.is_file() || latte_work_platform::fs::is_link(&meta) {
        return ProvidersFileStamp::absent();
    }
    #[cfg(windows)]
    let (meta, volume, file_id) = {
        let Ok(file) = std::fs::File::open(&path) else {
            return ProvidersFileStamp::absent();
        };
        let Ok(file_meta) = file.metadata() else {
            return ProvidersFileStamp::absent();
        };
        let Ok(identity) = latte_work_platform::fs::file_identity(&file) else {
            return ProvidersFileStamp::absent();
        };
        (file_meta, identity.volume, identity.file_id)
    };
    let modified_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    ProvidersFileStamp {
        exists: true,
        len: meta.len(),
        modified_nanos,
        #[cfg(unix)]
        dev: meta.dev(),
        #[cfg(unix)]
        ino: meta.ino(),
        #[cfg(windows)]
        volume,
        #[cfg(windows)]
        file_id,
    }
}

pub fn invalidate_cache() {
    if let Ok(mut state) = provider_cache().lock() {
        state.generation = state.generation.wrapping_add(1);
        state.entry = None;
    }
}

fn read_cached_view(directory: &Path) -> anyhow::Result<ProviderView> {
    read_cached_view_inner(directory, || {})
}

fn read_cached_view_inner(
    directory: &Path,
    after_unlock: impl FnOnce(),
) -> anyhow::Result<ProviderView> {
    let before_stamp = compute_providers_stamp(directory);
    let observed_generation = if let Ok(state) = provider_cache().lock() {
        if before_stamp.exists
            && let Some(cached) = state.entry.as_ref()
            && cached.directory == directory
            && cached.stamp == before_stamp
        {
            return Ok(cached.view.clone());
        }
        state.generation
    } else {
        0
    };

    // Never hold the in-memory cache mutex across disk `flock` acquisition.
    // Capture `locked_stamp` while `ProviderStore` still holds `providers.lock`
    // so `view` can never be paired with a newer writer's `providers.json` stamp,
    // then immediately convert to `ProviderView` to drop `providers.lock`.
    let (locked_stamp, view) = {
        let store = ProviderStore::open(directory, None)?;
        let stamp = compute_providers_stamp(directory);
        (stamp, store.into_view())
    };
    after_unlock();

    let current_stamp = compute_providers_stamp(directory);
    if let Ok(mut state) = provider_cache().lock() {
        if state.generation != observed_generation {
            if current_stamp.exists
                && let Some(cached) = state.entry.as_ref()
                && cached.directory == directory
                && cached.stamp == current_stamp
            {
                return Ok(cached.view.clone());
            }
        } else if locked_stamp.exists && current_stamp == locked_stamp {
            state.entry = Some(CachedProviderView {
                directory: directory.to_path_buf(),
                stamp: locked_stamp,
                view: view.clone(),
            });
            return Ok(view);
        }
    }

    if current_stamp != locked_stamp {
        return ProviderView::open(directory, None);
    }
    Ok(view)
}

async fn with_readonly_store_in_dir<T: Send + 'static>(
    directory: PathBuf,
    operation: impl FnOnce(&ProviderView) -> anyhow::Result<T> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(move || {
        let view = read_cached_view(&directory)?;
        operation(&view)
    })
    .await
    .map_err(|err| {
        tracing::error!(
            target: "latte_work_desktop::providers",
            "App Provider store worker panicked or cancelled: {err}"
        );
        "App Provider 配置任务失败".to_owned()
    })?
    .map_err(|e| {
        let detail = format!("{e:#}");
        tracing::error!(
            target: "latte_work_desktop::providers",
            "App Provider store read failed: {detail}"
        );
        detail
    })
}

/// Read-only fast path that reuses a lock-free `ProviderView` in memory when
/// `providers.json` has not changed on disk.
pub async fn with_readonly_store<T: Send + 'static>(
    app: tauri::AppHandle,
    operation: impl FnOnce(&ProviderView) -> anyhow::Result<T> + Send + 'static,
) -> Result<T, String> {
    let directory = crate::app_config_dir(&app)?;
    with_readonly_store_in_dir(directory, operation).await
}

async fn with_store_in_dir<T: Send + 'static>(
    directory: PathBuf,
    operation: impl FnOnce(&mut ProviderStore) -> anyhow::Result<T> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(move || {
        let mut store = ProviderStore::open(&directory, None)?;
        match operation(&mut store) {
            Ok(value) => {
                // Capture the fresh stamp and lock-free view while we still hold
                // the exclusive OS lock, then let `store` drop and release `providers.lock`.
                let stamp = compute_providers_stamp(&directory);
                let view = store.view();
                if let Ok(mut state) = provider_cache().lock() {
                    state.generation = state.generation.wrapping_add(1);
                    state.entry = Some(CachedProviderView {
                        directory,
                        stamp,
                        view,
                    });
                }
                Ok(value)
            }
            Err(err) => {
                invalidate_cache();
                Err(err)
            }
        }
    })
    .await
    .map_err(|err| {
        tracing::error!(
            target: "latte_work_desktop::providers",
            "App Provider store worker panicked or cancelled: {err}"
        );
        "App Provider 配置任务失败".to_owned()
    })?
    .map_err(|e| {
        let detail = format!("{e:#}");
        tracing::error!(
            target: "latte_work_desktop::providers",
            "App Provider store operation failed: {detail}"
        );
        detail
    })
}

#[tauri::command]
pub async fn agent_environments(
    app: tauri::AppHandle,
    host_id: String,
) -> Result<std::collections::BTreeMap<String, latte_work_protocol::AgentEnvironment>, String> {
    with_readonly_store(app, move |store| store.environments_for_host(&host_id)).await
}

#[tauri::command]
pub async fn save_agent_environment(
    app: tauri::AppHandle,
    host_id: String,
    agent: String,
    environment: latte_work_protocol::AgentEnvironment,
    platform: Option<latte_work_client::SshPlatform>,
) -> Result<latte_work_protocol::AgentEnvironment, String> {
    let windows = if host_id == "local" {
        cfg!(windows)
    } else {
        platform == Some(latte_work_client::SshPlatform::Windows)
    };
    let syntax = if windows {
        latte_work_protocol::PathSyntax::Windows
    } else {
        latte_work_protocol::PathSyntax::Posix
    };
    with_store(app, move |store| {
        store.save_environment_for(&host_id, &agent, environment, syntax)
    })
    .await
}

pub async fn with_store<T: Send + 'static>(
    app: tauri::AppHandle,
    operation: impl FnOnce(&mut ProviderStore) -> anyhow::Result<T> + Send + 'static,
) -> Result<T, String> {
    let directory = crate::app_config_dir(&app)?;
    with_store_in_dir(directory, operation).await
}

#[tauri::command]
pub async fn provider_request(app: tauri::AppHandle, request: Request) -> Result<Response, String> {
    if matches!(request, Request::Providers) {
        return with_readonly_store(app, |store| Ok(store.list())).await;
    }
    with_store(app, move |store| match request {
        Request::Providers => Ok(store.list()),
        Request::SaveProvider { provider } => store.save(provider),
        Request::DeleteProvider { id } => store.delete(&id),
        _ => anyhow::bail!("此入口仅支持 App Provider 配置"),
    })
    .await
}

#[tauri::command]
pub async fn agent_providers(app: tauri::AppHandle, host_id: String) -> Result<Response, String> {
    with_readonly_store(app, move |store| store.list_for_host(&host_id)).await
}

#[tauri::command]
pub async fn bind_agent_provider(
    app: tauri::AppHandle,
    state: State<'_, Connections>,
    host_id: String,
    agent: String,
    provider_id: Option<String>,
) -> Result<Response, String> {
    // Compatibility comes from the selected host's advertised capabilities, never
    // the local Agent registry. Clearing a choice needs no online Agent at all.
    let protocols = if provider_id.is_some() {
        let client = state
            .clients
            .lock()
            .await
            .get(&host_id)
            .cloned()
            .ok_or("Host 未连接")?;
        let response = client.lock().await.hello_response().clone();
        match response {
            Response::Hello { agents, .. } => {
                agents
                    .into_iter()
                    .find(|a| a.id == agent)
                    .ok_or("此主机不支持该 Agent")?
                    .provider_protocols
            }
            Response::Error { message, .. } => return Err(message),
            _ => return Err("Agent 响应格式不匹配".into()),
        }
    } else {
        vec![]
    };
    with_store(app, move |store| {
        if let Some(id) = &provider_id {
            let Response::Providers { providers, .. } = store.list() else {
                unreachable!()
            };
            let provider = providers
                .iter()
                .find(|p| &p.id == id)
                .ok_or_else(|| anyhow::anyhow!("Provider 不存在"))?;
            if !protocols.contains(&provider.protocol) {
                anyhow::bail!("此 Code Agent 不支持所选 Provider 的协议");
            }
        }
        store.bind(&host_id, &agent, provider_id)
    })
    .await
}

#[tauri::command]
pub async fn fetch_provider_models(
    app: tauri::AppHandle,
    provider: latte_work_protocol::ProviderDraft,
) -> Result<Vec<latte_work_config::discovery::DiscoveredModel>, String> {
    let endpoint = with_readonly_store(app, move |store| store.model_endpoint(provider)).await?;
    tokio::task::spawn_blocking(move || endpoint.fetch())
        .await
        .map_err(|_| "获取模型任务失败".to_owned())?
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use latte_work_protocol::{ProviderAuth, ProviderDraft, ProviderProtocol, TurnProvider};
    use std::collections::BTreeMap;

    fn sample_draft(name: &str) -> ProviderDraft {
        ProviderDraft {
            id: None,
            name: name.into(),
            protocol: ProviderProtocol::AnthropicMessages,
            base_url: "https://api.example.com".into(),
            model: "claude-sonnet-4-5".into(),
            models: vec!["claude-sonnet-4-5".into()],
            models_1m: vec![],
            model_labels: BTreeMap::new(),
            auth: ProviderAuth::ApiKey,
            credential: Some("sk-test-123456".into()),
        }
    }

    #[tokio::test]
    async fn readonly_cache_never_retains_os_lock_across_sibling_churn_reloads_or_writes() {
        invalidate_cache();
        let dir = std::env::temp_dir().join(format!("lw-provider-cache-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        // 1. Initial read initializes `providers.json` and populates `PROVIDER_CACHE`.
        let initial =
            with_readonly_store_in_dir(dir.clone(), |view| view.launch_for_host("local", "claude"))
                .await
                .unwrap();
        assert!(matches!(initial, TurnProvider::Cli));

        // 2. Sibling churn in `config/` (such as `pending-resources/` or `hosts.json`)
        // must neither invalidate `providers.json` stamp nor trigger a self-deadlock.
        let stamp_before = compute_providers_stamp(&dir);
        let pending_dir = dir.join("pending-resources");
        std::fs::create_dir_all(&pending_dir).unwrap();
        std::fs::write(pending_dir.join("owner.json"), b"{}").unwrap();
        std::fs::write(dir.join("hosts.json"), b"[]").unwrap();
        assert_eq!(compute_providers_stamp(&dir), stamp_before);

        let after_sibling =
            with_readonly_store_in_dir(dir.clone(), |view| view.launch_for_host("local", "claude"))
                .await
                .unwrap();
        assert!(matches!(after_sibling, TurnProvider::Cli));

        // 3. Mutating via `with_store` while `PROVIDER_CACHE` is populated must not
        // self-deadlock on `providers.lock` and must refresh the cached view immediately.
        let saved_id = with_store_in_dir(dir.clone(), |store| {
            let Response::Providers { providers, .. } = store.save(sample_draft("Primary"))? else {
                unreachable!()
            };
            let id = providers[0].id.clone();
            store.bind("local", "claude", Some(id.clone()))?;
            Ok(id)
        })
        .await
        .unwrap();

        let after_write =
            with_readonly_store_in_dir(dir.clone(), |view| view.launch_for_host("local", "claude"))
                .await
                .unwrap();
        match after_write {
            TurnProvider::Snapshot(snap) => assert_eq!(snap.provider.id, saved_id),
            other => panic!(
                "expected Snapshot, got {:?}",
                std::mem::discriminant(&other)
            ),
        }

        // 4. An external/second-window `ProviderStore::open` update must acquire
        // `providers.lock` without contention and invalidate the stamp on the next read.
        {
            let mut external = ProviderStore::open(&dir, None).unwrap();
            external.bind("local", "claude", None).unwrap();
        }
        let after_external =
            with_readonly_store_in_dir(dir.clone(), |view| view.launch_for_host("local", "claude"))
                .await
                .unwrap();
        assert!(matches!(after_external, TurnProvider::Cli));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_write_after_reader_unlock_never_stamps_stale_snapshot_as_latest() {
        invalidate_cache();
        let dir =
            std::env::temp_dir().join(format!("lw-provider-cache-race-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        let (id_a, id_b) = {
            let mut store = ProviderStore::open(&dir, None).unwrap();
            let Response::Providers { providers, .. } =
                store.save(sample_draft("Provider A")).unwrap()
            else {
                unreachable!()
            };
            let id_a = providers[0].id.clone();
            let Response::Providers { providers, .. } =
                store.save(sample_draft("Provider B")).unwrap()
            else {
                unreachable!()
            };
            let id_b = providers
                .iter()
                .find(|item| item.name == "Provider B")
                .unwrap()
                .id
                .clone();
            store.bind("local", "claude", Some(id_a.clone())).unwrap();
            (id_a, id_b)
        };

        // Case 1: In-process writer switches A -> B right after slow reader drops `providers.lock`
        // and before slow reader updates `PROVIDER_CACHE`.
        invalidate_cache();
        let in_flight = read_cached_view_inner(&dir, || {
            let mut store = ProviderStore::open(&dir, None).unwrap();
            store.bind("local", "claude", Some(id_b.clone())).unwrap();
            let stamp = compute_providers_stamp(&dir);
            let view = store.view();
            let mut state = provider_cache().lock().unwrap();
            state.generation = state.generation.wrapping_add(1);
            state.entry = Some(CachedProviderView {
                directory: dir.clone(),
                stamp,
                view,
            });
        })
        .unwrap();
        match in_flight.launch_for_host("local", "claude").unwrap() {
            TurnProvider::Snapshot(snap) => assert_eq!(snap.provider.id, id_b),
            other => panic!(
                "expected Provider B snapshot on racing read, got {:?}",
                std::mem::discriminant(&other)
            ),
        }
        let subsequent = read_cached_view(&dir).unwrap();
        match subsequent.launch_for_host("local", "claude").unwrap() {
            TurnProvider::Snapshot(snap) => assert_eq!(snap.provider.id, id_b),
            other => panic!(
                "expected cached Provider B snapshot, got {:?}",
                std::mem::discriminant(&other)
            ),
        }

        // Case 2: Cross-process external writer switches B -> A right after slow reader
        // drops `providers.lock` (disk stamp changes without bumping in-memory generation).
        invalidate_cache();
        let external_race = read_cached_view_inner(&dir, || {
            let mut external = ProviderStore::open(&dir, None).unwrap();
            external
                .bind("local", "claude", Some(id_a.clone()))
                .unwrap();
        })
        .unwrap();
        match external_race.launch_for_host("local", "claude").unwrap() {
            TurnProvider::Snapshot(snap) => assert_eq!(snap.provider.id, id_a),
            other => panic!(
                "expected Provider A snapshot after external write, got {:?}",
                std::mem::discriminant(&other)
            ),
        }
        let after_external_race = read_cached_view(&dir).unwrap();
        match after_external_race
            .launch_for_host("local", "claude")
            .unwrap()
        {
            TurnProvider::Snapshot(snap) => assert_eq!(snap.provider.id, id_a),
            other => panic!(
                "expected fresh Provider A snapshot on subsequent read, got {:?}",
                std::mem::discriminant(&other)
            ),
        }
        assert_ne!(id_a, id_b);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
