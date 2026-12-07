//! The native App owns provider configuration; never route management through a host.
use crate::Connections;
use latte_work_config::ProviderStore;
use latte_work_protocol::{Request, Response};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};
use tauri::State;

type FileStamp = Vec<(String, u64, u128)>;

struct CachedProviderStore {
    directory: PathBuf,
    stamp: FileStamp,
    store: ProviderStore,
}

static PROVIDER_CACHE: OnceLock<Mutex<Option<CachedProviderStore>>> = OnceLock::new();

fn provider_cache() -> &'static Mutex<Option<CachedProviderStore>> {
    PROVIDER_CACHE.get_or_init(|| Mutex::new(None))
}

fn compute_dir_stamp(directory: &Path) -> FileStamp {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut items: FileStamp = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_owned();
            let meta = entry.metadata().ok()?;
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            Some((name, meta.len(), modified))
        })
        .collect();
    items.sort();
    items
}

pub fn invalidate_cache() {
    if let Ok(mut guard) = provider_cache().lock() {
        *guard = None;
    }
}

/// Read-only fast path that reuses a parsed `ProviderStore` in memory when the
/// underlying config directory files have not changed on disk.
pub async fn with_readonly_store<T: Send + 'static>(
    app: tauri::AppHandle,
    operation: impl FnOnce(&ProviderStore) -> anyhow::Result<T> + Send + 'static,
) -> Result<T, String> {
    let directory = crate::app_config_dir(&app)?;
    tokio::task::spawn_blocking(move || {
        let stamp = compute_dir_stamp(&directory);
        let mut guard = provider_cache()
            .lock()
            .map_err(|_| anyhow::anyhow!("Provider 缓存锁异常"))?;
        let needs_reload = guard
            .as_ref()
            .is_none_or(|cached| cached.directory != directory || cached.stamp != stamp);
        if needs_reload {
            let loaded = ProviderStore::open(&directory, None)?;
            *guard = Some(CachedProviderStore {
                directory,
                stamp,
                store: loaded,
            });
        }
        operation(&guard.as_ref().expect("populated").store)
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
    let result = with_store(app, move |store| {
        store.save_environment_for(&host_id, &agent, environment, syntax)
    })
    .await;
    invalidate_cache();
    result
}

pub async fn with_store<T: Send + 'static>(
    app: tauri::AppHandle,
    operation: impl FnOnce(&mut ProviderStore) -> anyhow::Result<T> + Send + 'static,
) -> Result<T, String> {
    let directory = crate::app_config_dir(&app)?;
    tokio::task::spawn_blocking(move || {
        let mut store = ProviderStore::open(&directory, None)?;
        let out = operation(&mut store);
        invalidate_cache();
        out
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
    let _unused_map: Option<HashMap<(), ()>> = None;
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
