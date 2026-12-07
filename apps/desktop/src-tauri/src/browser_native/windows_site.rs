use super::FindSession;
use latte_work_windows_webview::{self as native, CookieKey};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io,
    time::{Duration, Instant},
};
use tauri::{Url, Webview, webview::PlatformWebview};
use tokio::sync::oneshot;
mod icon;
const CHANGED: &str = "页面已变化，请重新查看网站数据";
const STALE: &str = "网站数据已变化，请重新查看后再清除";
const READ_ERROR: &str = "暂时无法读取当前网站数据，请重试";

async fn on_view<T: Send + 'static>(
    view: &Webview,
    f: impl FnOnce(PlatformWebview, oneshot::Sender<io::Result<T>>) + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = oneshot::channel();
    view.with_webview(move |p| {
        if !tx.is_closed() {
            f(p, tx);
        }
    })
    .map_err(|e| e.to_string())?;
    tokio::time::timeout(Duration::from_secs(5), rx)
        .await
        .map_err(|_| "浏览器操作超时，请重试")?
        .map_err(|_| "浏览器操作已取消")?
        .map_err(|e| e.to_string())
}
async fn document(view: &Webview) -> Result<(String, String), String> {
    on_view(view, |p, tx| {
        let _ = tx.send(native::document(&p.controller()));
    })
    .await
}
async fn cdp(
    view: &Webview,
    url: &str,
    method: &'static str,
    params: Value,
) -> Result<Value, String> {
    let url = url.to_owned();
    let reply = on_view(view, move |p, tx| {
        native::devtools(
            &p.controller(),
            &url,
            method,
            &params.to_string(),
            move |r| {
                let _ = tx.send(r);
            },
        )
    })
    .await?;
    let v: Value = serde_json::from_str(&reply).map_err(|_| READ_ERROR)?;
    if v.get("error").is_some() {
        return Err(READ_ERROR.into());
    }
    Ok(v)
}
// Read DOM metadata in an isolated world, without invoking page-defined JS accessors.
async fn inspect_dom(view: &Webview, url: &str, expression: &'static str) -> Result<Value, String> {
    let tree = cdp(view, url, "Page.getFrameTree", json!({})).await?;
    let frame = tree
        .pointer("/frameTree/frame/id")
        .and_then(Value::as_str)
        .ok_or(READ_ERROR)?;
    let world = cdp(
        view,
        url,
        "Page.createIsolatedWorld",
        json!({"frameId":frame,"worldName":"Continue site information"}),
    )
    .await?;
    let id = world["executionContextId"].as_i64().ok_or(READ_ERROR)?;
    let result = cdp(
        view,
        url,
        "Runtime.evaluate",
        json!({"contextId":id,"expression":expression,"returnByValue":true}),
    )
    .await?;
    result
        .pointer("/result/value")
        .cloned()
        .ok_or_else(|| READ_ERROR.into())
}
// A cancelled command must release its event registration on the controller STA.
struct SecuritySubscription {
    view: Webview,
    token: i64,
    url: String,
}
impl Drop for SecuritySubscription {
    fn drop(&mut self) {
        let token = self.token;
        let url = self.url.clone();
        let _ = self.view.with_webview(move |p| {
            let controller = p.controller();
            let _ = native::remove_security_listener(&controller, token);
            native::devtools(&controller, &url, "Security.disable", "{}", |_| {});
        });
    }
}
async fn security(view: &Webview, url: &str) -> Option<Value> {
    let (tx, rx) = oneshot::channel();
    let surface = view.clone();
    let address = url.to_owned();
    let _subscription = on_view(view, move |p, reply| {
        let result = native::security_listener(&p.controller(), move |r| {
            let _ = tx.send(r);
        })
        .map(|token| SecuritySubscription {
            view: surface,
            token,
            url: address,
        });
        let _ = reply.send(result);
    })
    .await
    .ok()?;
    let event = if cdp(view, url, "Security.enable", json!({})).await.is_ok() {
        tokio::time::timeout(Duration::from_secs(2), rx)
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(Result::ok)
    } else {
        None
    };
    let state: Value = serde_json::from_str(&event?).ok()?;
    state.get("visibleSecurityState").cloned()
}
fn site_info(url: &Url, title: &str, ready: bool, state: Option<&Value>) -> Value {
    let mut info = json!({"url":url.as_str(),"title":title.chars().take(256).collect::<String>(),"connection":"unknown"});
    if !ready {
        return info;
    }
    if url.scheme() == "http" {
        info["connection"] = "insecure".into();
    }
    if url.scheme() == "https"
        && let Some(state) = state
        && let Some(cert) = state.get("certificateSecurityState")
    {
        let mut fields = json!({});
        for (field, source) in [("subject", "subjectName"), ("issuer", "issuer")] {
            if let Some(value) = cert[source].as_str().filter(|s| !s.is_empty()) {
                fields[field] = value.chars().take(256).collect::<String>().into();
            }
        }
        if fields != json!({}) {
            info["certificate"] = fields;
        }
        if cert["certificateNetworkError"].is_null() {
            info["connection"] = match state["securityState"].as_str() {
                Some("secure") => "secure",
                Some("neutral" | "insecure") => "mixed",
                _ => "unknown",
            }
            .into();
        }
    }
    info
}
pub(super) async fn info(
    view: &Webview,
    want_icon: bool,
    session: &FindSession,
) -> Result<Value, String> {
    let _guard = session.site.lock().await;
    let (address, title) = document(view).await?;
    let url = Url::parse(&address).map_err(|e| e.to_string())?;
    const METADATA: &str = r#"({
        ready: document.readyState === 'complete',
        icons: Array.prototype.slice.call(document.querySelectorAll('link[rel~=icon i]'), 0, 8)
            .map(link => link.href).filter(href => href.length <= 8192)
    })"#;
    let metadata = inspect_dom(view, &address, METADATA)
        .await
        .unwrap_or(Value::Null);
    let ready = metadata["ready"].as_bool() == Some(true);
    let state = if ready && url.scheme() == "https" {
        security(view, &address).await
    } else {
        None
    };
    let mut result = site_info(&url, &title, ready, state.as_ref());
    if want_icon && let Some(icon) = icon::load(&url, &metadata["icons"]).await {
        result["icon"] = icon.into();
    }
    if document(view).await?.0 != address {
        return Err(CHANGED.into());
    }
    Ok(result)
}
#[cfg(test)]
mod native_test;
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn site_info_schema_requires_a_verified_https_state_and_bounds_the_title() {
        let url = Url::parse("https://example.com/path").unwrap();
        let title = "界".repeat(400);
        let mut security = json!({"securityState":"secure","certificateSecurityState":{"subjectName":"example.com","issuer":"Test CA"}});
        let info = site_info(&url, &title, true, Some(&security));
        assert_eq!(
            info,
            json!({"url":url.as_str(),"title":"界".repeat(256),"connection":"secure","certificate":{"subject":"example.com","issuer":"Test CA"}})
        );
        security["securityState"] = "neutral".into();
        assert_eq!(
            site_info(&url, "", true, Some(&security))["connection"],
            "mixed"
        );
        security["certificateSecurityState"]["certificateNetworkError"] = "expired".into();
        assert_eq!(
            site_info(&url, "", true, Some(&security))["connection"],
            "unknown"
        );
        assert_eq!(
            site_info(&url, "", false, Some(&security)),
            json!({"url":url.as_str(),"title":"","connection":"unknown"})
        );
        assert_eq!(
            site_info(&Url::parse("http://example.com").unwrap(), "", true, None)["connection"],
            "insecure"
        );
    }
    #[test]
    fn site_data_scope_rejects_sibling_domains_and_grants_are_per_surface_single_use() {
        for (host, domain, matches) in [
            ("a.EXAMPLE.com", ".example.com", true),
            ("example.com", "ample.com", false),
            ("a.example.com", "b.example.com", false),
            ("[::1]", "::1", true),
            ("127.0.0.1", "0.0.1", false),
        ] {
            assert_eq!(native::matches_domain(host, domain), matches);
        }
        let now = Instant::now();
        let deadline = now + Duration::from_secs(120);
        let url = "https://example.com/a";
        for (address, token, time, valid) in [
            (url, "abc", now, true),
            (url, "bad", now, false),
            ("https://example.com/b", "abc", now, false),
            (url, "abc", deadline, false),
        ] {
            let mut surface = SiteState {
                grant: Some(Grant {
                    url: url.into(),
                    token: "abc".into(),
                    expires: deadline,
                    cookies: BTreeSet::new(),
                    storage: BTreeSet::new(),
                }),
            };
            assert!(
                SiteState::default()
                    .consume(address, &json!(token), time)
                    .is_err()
            );
            assert_eq!(surface.consume(address, &json!(token), time).is_ok(), valid);
            assert!(surface.consume(url, &json!("abc"), now).is_err());
        }
    }
}
#[derive(Default)]
pub(super) struct SiteState {
    grant: Option<Grant>,
}
struct Grant {
    url: String,
    token: String,
    expires: Instant,
    cookies: BTreeSet<CookieKey>,
    storage: BTreeSet<String>,
}
impl SiteState {
    fn consume(&mut self, url: &str, token: &Value, now: Instant) -> Result<Grant, String> {
        self.grant
            .take()
            .filter(|g| g.url == url && token.as_str() == Some(g.token.as_str()) && now < g.expires)
            .ok_or_else(|| STALE.into())
    }
}
async fn cookies(
    view: &Webview,
    url: &str,
    host: &str,
    delete: Option<BTreeSet<CookieKey>>,
) -> Result<BTreeSet<CookieKey>, String> {
    let url = url.to_owned();
    let host = host.to_owned();
    on_view(view, move |p, tx| {
        native::cookies(&p.controller(), url, host, delete, move |r| {
            let _ = tx.send(r);
        })
    })
    .await
}
pub(super) async fn data(
    view: &Webview,
    query: &str,
    session: &FindSession,
) -> Result<Value, String> {
    let input: Value = serde_json::from_str(query).map_err(|_| CHANGED)?;
    let mut state = session.site.lock().await;
    let (address, _) = document(view).await?;
    let url = Url::parse(&address).map_err(|_| CHANGED)?;
    let host = url.host_str().ok_or(CHANGED)?;
    if !matches!(url.scheme(), "http" | "https")
        || !input["host"].as_str().is_some_and(|h| {
            h.trim_matches(['[', ']'])
                .eq_ignore_ascii_case(host.trim_matches(['[', ']']))
        })
    {
        state.grant = None;
        return Err(CHANGED.into());
    }
    if input["url"].as_str() != Some(&address) {
        state.grant = None;
        return Err(if input.get("token").is_some() {
            STALE
        } else {
            CHANGED
        }
        .into());
    }
    let origin = url.origin().ascii_serialization();
    if let Some(token) = input.get("token") {
        let grant = state.consume(&address, token, Instant::now())?;
        if !grant.cookies.is_empty() {
            cookies(view, &address, host, Some(grant.cookies)).await?;
        }
        let mut types = grant.storage;
        if types.remove("session_storage") {
            cdp(
                view,
                &address,
                "DOMStorage.clear",
                json!({"storageId":{"securityOrigin":origin,"isLocalStorage":false}}),
            )
            .await?;
        }
        if !types.is_empty() {
            let storage_types = types.into_iter().collect::<Vec<_>>().join(",");
            cdp(
                view,
                &address,
                "Storage.clearDataForOrigin",
                json!({"origin":origin,"storageTypes":storage_types}),
            )
            .await?;
        }
        return Ok(json!({"url":address,"cleared":true}));
    }
    state.grant = None;
    let keys = cookies(view, &address, host, None).await?;
    let usage = cdp(
        view,
        &address,
        "Storage.getUsageAndQuota",
        json!({"origin":origin}),
    )
    .await?;
    let mut storage = BTreeSet::new();
    for entry in usage["usageBreakdown"].as_array().ok_or(READ_ERROR)? {
        if let Some(kind) = entry["storageType"].as_str()
            && matches!(
                kind,
                "indexeddb"
                    | "cache_storage"
                    | "service_workers"
                    | "file_systems"
                    | "websql"
                    | "storage_buckets"
                    | "shared_storage"
            )
            && entry["usage"].as_f64().unwrap_or(0.) > 0.
        {
            storage.insert(kind.to_owned());
        }
    }
    let dom = inspect_dom(
        view,
        &address,
        "({local:localStorage.length,session:sessionStorage.length})",
    )
    .await?;
    for (key, kind) in [("local", "local_storage"), ("session", "session_storage")] {
        if dom[key].as_u64().ok_or(READ_ERROR)? > 0 {
            storage.insert(kind.into());
        }
    }
    let mut domains: BTreeSet<_> = keys
        .iter()
        .map(|k| k.domain.trim_start_matches('.').to_lowercase())
        .collect();
    if !storage.is_empty() {
        domains.insert(host.into());
    }
    if domains.len() > 8 {
        return Err("网站数据范围过大，请稍后重试".into());
    }
    let mut types: BTreeSet<_> = storage
        .iter()
        .map(|kind| {
            match kind.as_str() {
                "local_storage" => "LocalStorage",
                "session_storage" => "SessionStorage",
                "indexeddb" => "IndexedDBDatabases",
                "cache_storage" => "CacheStorage",
                "service_workers" => "ServiceWorkerRegistrations",
                "file_systems" => "FileSystem",
                "websql" => "WebSQLDatabases",
                other => other,
            }
            .to_owned()
        })
        .collect();
    if !keys.is_empty() {
        types.insert("Cookies".into());
    }
    if document(view).await?.0 != address {
        return Err(CHANGED.into());
    }
    let token = uuid::Uuid::new_v4().to_string();
    let result = json!({"url":address,"token":token,"domains":domains,"types":types});
    state.grant = Some(Grant {
        url: address,
        token,
        cookies: keys,
        storage,
        expires: Instant::now() + Duration::from_secs(120),
    });
    Ok(result)
}
