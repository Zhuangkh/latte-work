//! App-owned browser surfaces. Remote pages never receive main-WebView capabilities.
use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager, Webview, WebviewUrl, webview::WebviewBuilder};
use tauri_plugin_opener::OpenerExt;

fn caller(view: &Webview) -> Result<(), String> {
    if view.label() != "main" {
        return Err("浏览器操作只能由工作台发起".into());
    }
    Ok(())
}
pub(crate) fn check_caller(view: &Webview) -> Result<(), String> {
    caller(view)
}
pub(crate) fn validate_link(value: &str, dev: Option<&tauri::Url>) -> Result<tauri::Url, String> {
    parse_url(value, dev)
}
fn label(id: &str) -> Result<String, String> {
    let id = uuid::Uuid::parse_str(id).map_err(|_| "浏览器标签无效")?;
    Ok(format!("browser-{id}"))
}
fn allowed(url: &tauri::Url, dev: Option<&tauri::Url>) -> bool {
    url.as_str().len() <= 8192
        && matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && !matches!(url.host_str(), Some("tauri.localhost" | "ipc.localhost"))
        && !dev.is_some_and(|dev| dev.origin() == url.origin())
}
const BLOCKED_EXTERNAL_SCHEMES: &[&str] = &[
    "http",
    "https",
    "ws",
    "wss",
    "about",
    "javascript",
    "vbscript",
    "data",
    "blob",
    "view-source",
    "wyciwyg",
    "tauri",
    "ipc",
    "wry",
    "chrome",
    "chrome-extension",
    "devtools",
    "edge",
    "moz-extension",
    "safari-extension",
    "safari-web-extension",
    "webkit",
    "resource",
    "file",
    "smb",
    "cifs",
    "afp",
    "nfs",
    "ftp",
    "ftps",
    "sftp",
    "webdav",
    "dav",
    "davs",
    "jar",
    "applescript",
    "ssh",
    "telnet",
    "rlogin",
    "search",
    "search-ms",
];
fn external_app_allowed(url: &tauri::Url) -> bool {
    let raw = url.as_str();
    if raw.len() > 8192 || raw.starts_with('-') || raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return false;
    }
    let scheme = url.scheme();
    if scheme.is_empty() || scheme.len() > 64 {
        return false;
    }
    let mut bytes = scheme.bytes();
    if !bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        || !bytes.all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.')
        })
    {
        return false;
    }
    !BLOCKED_EXTERNAL_SCHEMES.contains(&scheme)
        && url.username().is_empty()
        && url.password().is_none()
        && (url.has_authority() || !url.path().is_empty() || url.query().is_some())
}
fn page_scope(url: &tauri::Url) -> Option<String> {
    if url.as_str() == "about:blank" {
        return Some("about:blank".into());
    }
    if matches!(url.scheme(), "http" | "https") && url.host_str().is_some() {
        return Some(url.origin().ascii_serialization());
    }
    None
}
fn site_host(url: &tauri::Url) -> Option<String> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?;
    match url.port() {
        Some(port) => Some(format!("{host}:{port}")),
        None => Some(host.to_string()),
    }
}
fn parse_url(value: &str, dev: Option<&tauri::Url>) -> Result<tauri::Url, String> {
    if value.len() > 8192 {
        return Err("链接过长".into());
    }
    let url = tauri::Url::parse(value).map_err(|_| "请输入完整的 HTTP 或 HTTPS 链接")?;
    if !allowed(&url, dev) {
        return Err("仅支持打开普通 HTTP 或 HTTPS 网页".into());
    }
    Ok(url)
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct BrowserEvent {
    id: String,
    url: String,
    title: Option<String>,
    record: bool,
}
fn notify(view: &Webview, id: String, url: String, title: Option<String>, record: bool) {
    let _ = view.app_handle().emit_to(
        "main",
        "browser-location",
        BrowserEvent {
            id,
            url,
            title,
            record,
        },
    );
}
#[derive(Deserialize)]
pub struct Bounds {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}
impl Bounds {
    fn validate(&self) -> Result<(), String> {
        if [self.x, self.y, self.width, self.height]
            .iter()
            .any(|v| !v.is_finite() || *v < 0.0 || *v > 32768.0)
            || self.width < 1.0
            || self.height < 1.0
        {
            return Err("浏览器区域无效".into());
        }
        Ok(())
    }
}
#[cfg(windows)]
fn browser_profile_dir(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    let base = app.path().app_local_data_dir().map_err(|e| e.to_string())?;
    latte_work_platform::fs::prepare_state_dir(&base).map_err(|e| e.to_string())?;
    let profile = base.join("browser-profile");
    latte_work_platform::fs::prepare_state_dir(&profile).map_err(|e| e.to_string())
}
#[tauri::command]
pub async fn browser_create(
    view: Webview,
    id: String,
    url: String,
    bounds: Bounds,
) -> Result<(), String> {
    caller(&view)?;
    bounds.validate()?;
    let name = label(&id)?;
    let app = view.app_handle();
    if app
        .webviews()
        .keys()
        .filter(|key| key.starts_with("browser-"))
        .count()
        >= 16
    {
        return Err("最多同时激活 16 个浏览器标签".into());
    }
    let dev = app.config().build.dev_url.clone();
    let initial = if url.is_empty() {
        tauri::Url::parse("about:blank").map_err(|e| e.to_string())?
    } else {
        parse_url(&url, dev.as_ref())?
    };
    if let Ok(mut external) = app.state::<Tools>().external.lock() {
        external.init_tab(&name, &initial, std::time::Instant::now());
    }
    let page_id = id.clone();
    let title_id = id.clone();
    let popup_id = id.clone();
    let popup_app = app.clone();
    let popup_dev = dev.clone();
    let navigation_app = app.clone();
    let builder = WebviewBuilder::new(name.clone(), WebviewUrl::External(initial));
    #[cfg(not(windows))]
    let builder = builder
        // macos_browser.m replaces this nonpersistent store with a shared,
        // isolated browser profile (persistent on macOS 14+).
        .incognito(true);
    #[cfg(windows)]
    let builder = builder
        // Keep browser tabs in a shared, persistent WebView2 profile separate
        // from the main desktop UI's default profile.
        .data_directory(browser_profile_dir(app)?);
    let builder = builder
        .on_navigation(move |url| {
            let name = format!("browser-{page_id}");
            let tools = navigation_app.state::<Tools>();
            if url.as_str() == "about:blank" || allowed(url, dev.as_ref()) {
                if let Ok(mut external) = tools.external.lock() {
                    external.note_navigation(&name, url, std::time::Instant::now());
                }
                // A genuine navigation supersedes a data-clear refresh that failed.
                if let Ok(mut ignored) = tools.suppressed.lock()
                    && ignored.get(&name).is_some_and(|old| old != url.as_str())
                {
                    ignored.remove(&name);
                }
                return true;
            }
            if external_app_allowed(url) {
                request_external_app(&navigation_app, &page_id, url.clone(), false);
            }
            false
        })
        .on_page_load(move |view, payload| {
            let invalidated = view
                .app_handle()
                .state::<Tools>()
                .external
                .lock()
                .map(|mut external| external.note_page_load(view.label(), payload.url()))
                .unwrap_or(false);
            if invalidated {
                let _ = view.app_handle().emit_to(
                    "main",
                    "browser-external-app-invalidated",
                    serde_json::json!({ "id": id }),
                );
            }
            let finished = matches!(payload.event(), tauri::webview::PageLoadEvent::Finished);
            if !finished {
                let tools = view.app_handle().state::<Tools>();
                let previous = tools
                    .find_terms
                    .lock()
                    .ok()
                    .and_then(|mut terms| terms.get_mut(&id).map(FindState::reset));
                if let Some(previous) = previous {
                    let reset_view = view.clone();
                    let reset_id = id.clone();
                    tauri::async_runtime::spawn(async move {
                        if let Err(error) =
                            super::browser_native::stop_find(&reset_view, &previous).await
                        {
                            let _ = reset_view.app_handle().emit_to(
                                "main",
                                "browser-find-error",
                                serde_json::json!({"id": reset_id, "error": error}),
                            );
                        }
                    });
                }
            }
            let ignored = finished
                && view
                    .app_handle()
                    .state::<Tools>()
                    .suppressed
                    .lock()
                    .map(|mut ignored| ignored.remove(view.label()).is_some())
                    .unwrap_or(true);
            notify(
                &view,
                id.clone(),
                payload.url().to_string(),
                None,
                finished && !ignored,
            );
        })
        .on_document_title_changed(move |view, title| {
            if let Ok(url) = view.url() {
                notify(
                    &view,
                    title_id.clone(),
                    url.to_string(),
                    Some(title.chars().take(256).collect()),
                    false,
                );
            }
        })
        .on_new_window(move |url, _| {
            if allowed(&url, popup_dev.as_ref()) {
                let _ = popup_app.emit_to(
                    "main",
                    "browser-new-tab",
                    BrowserEvent {
                        id: popup_id.clone(),
                        url: url.to_string(),
                        title: None,
                        record: false,
                    },
                );
            } else if external_app_allowed(&url) {
                request_external_app(&popup_app, &popup_id, url, true);
            }
            tauri::webview::NewWindowResponse::Deny
        })
        .on_download(super::browser_downloads::handle);
    let browser = match view.window().add_child(
        builder,
        tauri::LogicalPosition::new(bounds.x, bounds.y),
        tauri::LogicalSize::new(bounds.width, bounds.height),
    ) {
        Ok(browser) => browser,
        Err(error) => {
            if let Ok(mut external) = app.state::<Tools>().external.lock() {
                external.remove(&name);
            }
            return Err(error.to_string());
        }
    };
    #[cfg(windows)]
    {
        let shortcut_app = app.clone();
        let _ = browser.with_webview(move |platform| {
            let _ = latte_work_windows_webview::browser_shortcut_listener(
                &platform.controller(),
                move |action| {
                    if matches!(action, "find" | "history")
                        && let Some(main) = shortcut_app.get_webview("main")
                    {
                        let _ = main.set_focus();
                    }
                    let _ = shortcut_app.emit_to("main", "browser-shortcut", action);
                },
            );
        });
    }
    browser.hide().map_err(|e| e.to_string())
}
#[tauri::command]
pub async fn browser_sync(view: Webview, id: String, bounds: Option<Bounds>) -> Result<(), String> {
    caller(&view)?;
    let name = label(&id)?;
    let browser = view
        .app_handle()
        .get_webview(&name)
        .ok_or("浏览器标签已关闭")?;
    if let Some(bounds) = bounds {
        bounds.validate()?;
        browser
            .set_bounds(tauri::Rect {
                position: tauri::LogicalPosition::new(bounds.x, bounds.y).into(),
                size: tauri::LogicalSize::new(bounds.width, bounds.height).into(),
            })
            .map_err(|e| e.to_string())?;
        browser.show().map_err(|e| e.to_string())?;
        if let Ok(mut external) = view.app_handle().state::<Tools>().external.lock() {
            external.set_visible(&name, true);
        }
        Ok(())
    } else {
        if let Ok(mut external) = view.app_handle().state::<Tools>().external.lock() {
            external.set_visible(&name, false);
        }
        browser.hide().map_err(|e| e.to_string())
    }
}
#[tauri::command]
pub async fn browser_site_data(
    view: Webview,
    id: String,
    url: String,
    token: Option<String>,
) -> Result<serde_json::Value, String> {
    caller(&view)?;
    let expected = parse_url(&url, view.app_handle().config().build.dev_url.as_ref())?;
    let state = view.app_handle().state::<Tools>();
    let _guard = state
        .operation
        .try_lock()
        .map_err(|_| "浏览器操作进行中，请稍后再试")?;
    let browser = view
        .app_handle()
        .get_webview(&label(&id)?)
        .ok_or("浏览器标签已关闭")?;
    #[cfg(not(windows))]
    if browser.url().map_err(|e| e.to_string())? != expected {
        return Err("页面已变化，请重新查看网站数据".into());
    }
    let mut query = serde_json::json!({"host": expected.host_str().ok_or("站点地址无效")?, "url": expected.as_str()});
    if let Some(token) = token {
        #[cfg(not(windows))]
        uuid::Uuid::parse_str(&token).map_err(|_| "网站数据确认已失效")?;
        query["token"] = token.into();
    }
    let session = state.find_session(&id)?;
    let (result, _) = super::browser_native::run(
        &browser,
        "site-data",
        &query.to_string(),
        false,
        false,
        &session,
    )
    .await?;
    // Clearing only removes the records bound to this view's one-shot token.
    // Reload this page; other site tabs retain their normal navigation state.
    if result.get("cleared").and_then(serde_json::Value::as_bool) == Some(true)
        && browser.url().ok().as_ref() == Some(&expected)
    {
        state
            .suppressed
            .lock()
            .map_err(|e| e.to_string())?
            .insert(browser.label().to_string(), expected.to_string());
        if browser.reload().is_err() {
            return Ok(serde_json::json!({"cleared":true,"reloadFailed":true}));
        }
    }
    Ok(result)
}
#[tauri::command]
pub async fn browser_site_info(
    view: Webview,
    id: String,
    icon: bool,
) -> Result<serde_json::Value, String> {
    caller(&view)?;
    let browser = view
        .app_handle()
        .get_webview(&label(&id)?)
        .ok_or("浏览器标签已关闭")?;
    let session = view.app_handle().state::<Tools>().find_session(&id)?;
    let (info, _) = super::browser_native::run(
        &browser,
        "site-info",
        if icon { "icon" } else { "" },
        false,
        false,
        &session,
    )
    .await?;
    let url = info
        .get("url")
        .and_then(serde_json::Value::as_str)
        .ok_or("网页地址不可用")?;
    parse_url(url, view.app_handle().config().build.dev_url.as_ref())?;
    Ok(info)
}
#[tauri::command]
pub async fn browser_action(
    view: Webview,
    id: String,
    action: String,
    url: Option<String>,
    zoom: Option<f64>,
) -> Result<(), String> {
    caller(&view)?;
    let name = label(&id)?;
    let browser = view
        .app_handle()
        .get_webview(&name)
        .ok_or("浏览器标签已关闭")?;
    let is_navigation_action =
        matches!(action.as_str(), "navigate" | "back" | "forward" | "reload");
    if is_navigation_action {
        let previous = view
            .app_handle()
            .state::<Tools>()
            .find_terms
            .lock()
            .map_err(|e| e.to_string())?
            .get_mut(&id)
            .map(FindState::reset);
        if let Some(previous) = previous {
            super::browser_native::stop_find(&browser, &previous).await?;
        }
    }
    let result = match action.as_str() {
        "navigate" => browser.navigate(parse_url(
            url.as_deref().unwrap_or(""),
            view.app_handle().config().build.dev_url.as_ref(),
        )?),
        "back" => browser.eval("history.back()"),
        "forward" => browser.eval("history.forward()"),
        "reload" => browser.reload(),
        "print" => browser.print(),
        "zoom" => {
            let scale = zoom.ok_or("缺少缩放比例")?;
            if !scale.is_finite() || !(0.25..=3.0).contains(&scale) {
                return Err("缩放比例无效".into());
            }
            browser.set_zoom(scale)
        }
        _ => return Err("浏览器操作无效".into()),
    };
    result.map_err(|e| e.to_string())?;
    if is_navigation_action
        && view
            .app_handle()
            .state::<Tools>()
            .external
            .lock()
            .map(|mut external| external.invalidate_slot(&name))
            .unwrap_or(false)
    {
        let _ = view.app_handle().emit_to(
            "main",
            "browser-external-app-invalidated",
            serde_json::json!({ "id": id }),
        );
    }
    Ok(())
}
const EXTERNAL_RESOLVE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
const EXTERNAL_APP_GRANT_TTL: std::time::Duration = std::time::Duration::from_secs(120);
const PROVISIONAL_SOURCE_WINDOW: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
struct ResolvedExternalApp {
    app_path: String,
    bundle_id: String,
}

#[derive(Clone, Debug)]
struct ExternalAppGrant {
    token: String,
    committed_fence: Option<String>,
    target_url: tauri::Url,
    target_app: Option<ResolvedExternalApp>,
    expires_at: std::time::Instant,
}

#[derive(Clone, Debug)]
struct CapturedSource {
    reservation: u64,
    request_scope: String,
    site: Option<String>,
    frame_verified: bool,
    triggered_at_us: u64,
}

#[cfg(any(target_os = "macos", test))]
fn resolve_native_source(
    source_found: bool,
    native_scope: Option<&str>,
) -> (String, Option<String>) {
    if !source_found {
        return ("about:blank".into(), None);
    }
    let Some(raw) = native_scope
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return ("about:blank".into(), None);
    };
    if raw == "about:blank" {
        return ("about:blank".into(), None);
    }
    if let Ok(parsed) = tauri::Url::parse(raw)
        && let Some(scope) = page_scope(&parsed)
    {
        return (scope, site_host(&parsed));
    }
    ("about:blank".into(), None)
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExternalAppEvent {
    id: String,
    token: String,
    url: String,
    scheme: String,
    app_name: Option<String>,
    site: Option<String>,
    scope: String,
    ttl_ms: u64,
}

enum ExternalSlot {
    Resolving {
        reservation: u64,
        started_at: std::time::Instant,
        committed_fence: Option<String>,
    },
    Pending(ExternalAppGrant),
}

#[derive(Default)]
struct TabNavigationState {
    committed_url: Option<tauri::Url>,
    provisional_nav: Option<(tauri::Url, std::time::Instant)>,
    visible: bool,
}

#[derive(Default)]
struct ExternalAppStore {
    next_reservation: u64,
    tabs: std::collections::HashMap<String, TabNavigationState>,
    slots: std::collections::HashMap<String, ExternalSlot>,
}

impl ExternalAppStore {
    fn init_tab(&mut self, label: &str, initial: &tauri::Url, now: std::time::Instant) {
        self.slots.remove(label);
        self.tabs.insert(
            label.to_string(),
            TabNavigationState {
                committed_url: None,
                provisional_nav: Some((initial.clone(), now)),
                visible: false,
            },
        );
    }

    fn set_visible(&mut self, label: &str, visible: bool) {
        self.tabs.entry(label.to_string()).or_default().visible = visible;
    }

    fn is_visible(&self, label: &str) -> bool {
        self.tabs.get(label).is_some_and(|tab| tab.visible)
    }

    fn note_navigation(&mut self, label: &str, url: &tauri::Url, now: std::time::Instant) {
        self.tabs
            .entry(label.to_string())
            .or_default()
            .provisional_nav = Some((url.clone(), now));
    }

    fn note_page_load(&mut self, label: &str, url: &tauri::Url) -> bool {
        let tab = self.tabs.entry(label.to_string()).or_default();
        tab.committed_url = Some(url.clone());
        tab.provisional_nav = None;
        let new_scope = page_scope(url);
        let invalidate = match self.slots.get(label) {
            Some(ExternalSlot::Pending(grant)) => match &grant.committed_fence {
                Some(fence) => new_scope.as_deref() != Some(fence.as_str()),
                None => true,
            },
            Some(ExternalSlot::Resolving {
                committed_fence, ..
            }) => match committed_fence {
                Some(fence) => new_scope.as_deref() != Some(fence.as_str()),
                None => true,
            },
            None => false,
        };
        if invalidate {
            self.slots.remove(label);
            true
        } else {
            false
        }
    }

    fn begin_resolve(
        &mut self,
        label: &str,
        from_new_window: bool,
        now: std::time::Instant,
    ) -> Option<CapturedSource> {
        match self.slots.get(label) {
            Some(ExternalSlot::Resolving { started_at, .. })
                if now.saturating_duration_since(*started_at) < EXTERNAL_RESOLVE_TIMEOUT =>
            {
                return None;
            }
            Some(ExternalSlot::Pending(grant)) if now < grant.expires_at => {
                return None;
            }
            _ => {}
        }
        let tab = self.tabs.get_mut(label)?;
        let source_url = if from_new_window {
            tab.committed_url
                .as_ref()
                .or_else(|| tab.provisional_nav.as_ref().map(|(url, _)| url))?
                .clone()
        } else if let Some(committed) = tab.committed_url.clone() {
            match tab.provisional_nav.take() {
                Some((provisional, at))
                    if now.saturating_duration_since(at) <= PROVISIONAL_SOURCE_WINDOW =>
                {
                    provisional
                }
                _ => committed,
            }
        } else {
            tab.provisional_nav.as_ref().map(|(url, _)| url.clone())?
        };
        let request_scope = page_scope(&source_url)?;
        let site = site_host(&source_url);
        let frame_verified = tab.committed_url.is_none();
        let committed_fence = tab.committed_url.as_ref().and_then(page_scope);
        self.next_reservation = self.next_reservation.wrapping_add(1).max(1);
        let reservation = self.next_reservation;
        self.slots.insert(
            label.to_string(),
            ExternalSlot::Resolving {
                reservation,
                started_at: now,
                committed_fence,
            },
        );
        let triggered_at_us = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_micros() as u64)
            .unwrap_or(0);
        Some(CapturedSource {
            reservation,
            request_scope,
            site,
            frame_verified,
            triggered_at_us,
        })
    }

    fn finish_resolve(
        &mut self,
        label: &str,
        reservation: u64,
        mut grant: ExternalAppGrant,
    ) -> bool {
        let Some(ExternalSlot::Resolving {
            reservation: active,
            committed_fence,
            ..
        }) = self.slots.get(label)
        else {
            return false;
        };
        if *active != reservation {
            return false;
        }
        let expected_fence = committed_fence.clone();
        let Some(tab) = self.tabs.get(label) else {
            self.slots.remove(label);
            return false;
        };
        if tab.committed_url.as_ref().and_then(page_scope) != expected_fence {
            self.slots.remove(label);
            return false;
        }
        grant.committed_fence = expected_fence;
        self.slots
            .insert(label.to_string(), ExternalSlot::Pending(grant));
        true
    }

    fn cancel_resolve(&mut self, label: &str, reservation: u64) {
        if matches!(
            self.slots.get(label),
            Some(ExternalSlot::Resolving { reservation: active, .. }) if *active == reservation
        ) {
            self.slots.remove(label);
        }
    }

    fn dismiss(&mut self, label: &str, token: &str) {
        if matches!(
            self.slots.get(label),
            Some(ExternalSlot::Pending(grant)) if grant.token == token
        ) {
            self.slots.remove(label);
        }
    }

    fn consume(
        &mut self,
        label: &str,
        token: &str,
        now: std::time::Instant,
    ) -> Result<(tauri::Url, Option<ResolvedExternalApp>), String> {
        let Some(ExternalSlot::Pending(grant)) = self.slots.get(label) else {
            return Err("外部应用请求已过期，请在页面中重新点击".into());
        };
        if grant.token != token {
            return Err("外部应用确认已失效，请在页面中重新点击".into());
        }
        let grant = grant.clone();
        // Single-use: consume immediately before checking expiry or launching.
        self.slots.remove(label);
        if now >= grant.expires_at {
            return Err("外部应用确认已过期，请在页面中重新点击".into());
        }
        let Some(tab) = self.tabs.get(label) else {
            return Err("浏览器标签已关闭".into());
        };
        if tab.committed_url.as_ref().and_then(page_scope) != grant.committed_fence {
            return Err("页面已变化，请在页面中重新操作".into());
        }
        if !external_app_allowed(&grant.target_url) {
            return Err("不支持打开此类型的外部链接".into());
        }
        Ok((grant.target_url, grant.target_app))
    }

    fn invalidate_slot(&mut self, label: &str) -> bool {
        self.slots.remove(label).is_some()
    }

    fn remove(&mut self, label: &str) {
        self.slots.remove(label);
        self.tabs.remove(label);
    }

    fn clear(&mut self) {
        self.slots.clear();
        self.tabs.clear();
    }
}

async fn prepare_external_app(
    app: &tauri::AppHandle,
    name: &str,
    id: &str,
    captured: CapturedSource,
    target: tauri::Url,
) -> Option<(ExternalAppGrant, ExternalAppEvent)> {
    let browser = app.get_webview(name)?;
    #[cfg(target_os = "macos")]
    let (app_name, target_app, request_scope, site) = {
        let (send, receive) = tokio::sync::oneshot::channel();
        browser
            .with_webview(move |platform| {
                let _ = send.send(platform.inner() as usize);
            })
            .ok()?;
        let browser_ptr = tokio::time::timeout(std::time::Duration::from_secs(5), receive)
            .await
            .ok()?
            .ok()?;
        let query = serde_json::json!({
            "url": target.as_str(),
            "browserView": browser_ptr.to_string(),
            "triggeredAtUs": captured.triggered_at_us,
        });
        let bridge_view = app.get_webview("main").or_else(|| app.get_webview(name))?;
        let (result, _) = super::browser_native::run(
            &bridge_view,
            "resolve-app",
            &query.to_string(),
            false,
            false,
            &Default::default(),
        )
        .await
        .ok()?;
        if result.get("installed").and_then(serde_json::Value::as_bool) != Some(true) {
            return None;
        }
        let app_path = result
            .get("appPath")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())?
            .to_owned();
        let bundle_id = result
            .get("bundleId")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let app_name = result
            .get("appName")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let _ = (
            &captured.request_scope,
            &captured.site,
            captured.frame_verified,
        );
        let (resolved_scope, resolved_site) = resolve_native_source(
            result
                .get("sourceFound")
                .and_then(serde_json::Value::as_bool)
                == Some(true),
            result
                .get("sourceScope")
                .and_then(serde_json::Value::as_str),
        );
        (
            app_name,
            Some(ResolvedExternalApp {
                app_path,
                bundle_id,
            }),
            resolved_scope,
            resolved_site,
        )
    };
    #[cfg(not(target_os = "macos"))]
    let (app_name, target_app, request_scope, site): (
        Option<String>,
        Option<ResolvedExternalApp>,
        String,
        Option<String>,
    ) = {
        let _ = &browser;
        let _ = captured.triggered_at_us;
        let (resolved_scope, resolved_site) = if captured.frame_verified {
            (captured.request_scope, captured.site)
        } else {
            ("about:blank".into(), None)
        };
        (None, None, resolved_scope, resolved_site)
    };

    app.get_webview(name)?;
    let token = uuid::Uuid::new_v4().to_string();
    let scheme = target.scheme().to_string();
    let url = target.to_string();
    let scope = request_scope;
    let grant = ExternalAppGrant {
        token: token.clone(),
        committed_fence: None,
        target_url: target,
        target_app,
        expires_at: std::time::Instant::now() + EXTERNAL_APP_GRANT_TTL,
    };
    let event = ExternalAppEvent {
        id: id.to_string(),
        token,
        url,
        scheme,
        app_name,
        site,
        scope,
        ttl_ms: EXTERNAL_APP_GRANT_TTL.as_millis() as u64,
    };
    Some((grant, event))
}

fn request_external_app(
    app: &tauri::AppHandle,
    id: &str,
    target: tauri::Url,
    from_new_window: bool,
) {
    let name = format!("browser-{id}");
    let captured = {
        let tools = app.state::<Tools>();
        let Ok(mut external) = tools.external.lock() else {
            return;
        };
        external.begin_resolve(&name, from_new_window, std::time::Instant::now())
    };
    let Some(captured) = captured else {
        return;
    };
    let reservation = captured.reservation;
    let app = app.clone();
    let id = id.to_string();
    tauri::async_runtime::spawn(async move {
        let outcome = prepare_external_app(&app, &name, &id, captured, target).await;
        let emitted = {
            let tools = app.state::<Tools>();
            let Ok(mut external) = tools.external.lock() else {
                return;
            };
            match outcome {
                Some((grant, event)) => {
                    if external.finish_resolve(&name, reservation, grant) {
                        Some((event, external.is_visible(&name)))
                    } else {
                        None
                    }
                }
                None => {
                    external.cancel_resolve(&name, reservation);
                    None
                }
            }
        };
        if let Some((event, is_visible)) = emitted {
            if is_visible
                && let Some(main) = app.get_webview("main")
                && main.window().is_focused().unwrap_or(false)
            {
                let _ = main.set_focus();
            }
            let _ = app.emit_to("main", "browser-external-app", event);
        }
    });
}

#[derive(Default)]
pub struct Tools {
    operation: tokio::sync::Mutex<()>,
    suppressed: std::sync::Mutex<std::collections::HashMap<String, String>>,
    find_terms: std::sync::Mutex<std::collections::HashMap<String, FindState>>,
    external: std::sync::Mutex<ExternalAppStore>,
}
impl Tools {
    fn find_session(&self, id: &str) -> Result<super::browser_native::FindSession, String> {
        let mut terms = self.find_terms.lock().map_err(|e| e.to_string())?;
        Ok(terms.entry(id.to_owned()).or_default().session.clone())
    }
}
#[derive(Clone, Default)]
struct FindState {
    query: Option<String>,
    session: super::browser_native::FindSession,
    revision: u64,
}
impl FindState {
    fn begin(&mut self) -> u64 {
        self.revision += 1;
        self.revision
    }

    fn reset(&mut self) -> super::browser_native::FindSession {
        self.revision += 1;
        self.query = None;
        self.session.cancel();
        self.session.clone()
    }

    fn complete(&mut self, revision: u64, query: Option<String>) {
        // Native cleanup owns cancellation. Completion only owns this cache revision.
        if self.revision == revision {
            self.query = query;
        }
    }
}
#[tauri::command]
pub async fn browser_find(
    view: Webview,
    id: String,
    query: String,
    backwards: bool,
) -> Result<bool, String> {
    caller(&view)?;
    if query.chars().count() > 512 {
        return Err("查找内容过长".into());
    }
    let state = view.app_handle().state::<Tools>();
    let browser = view
        .app_handle()
        .get_webview(&label(&id)?)
        .ok_or("浏览器标签已关闭")?;
    // Reset must cancel an in-flight Start, even while the operation gate is held.
    if query.is_empty() {
        let previous = state
            .find_terms
            .lock()
            .map_err(|e| e.to_string())?
            .entry(id)
            .or_default()
            .reset();
        super::browser_native::stop_find(&browser, &previous).await?;
        return Ok(false);
    }
    let _guard = state
        .operation
        .try_lock()
        .map_err(|_| "浏览器操作进行中，请稍后再试")?;
    let (current, revision) = {
        let mut terms = state.find_terms.lock().map_err(|e| e.to_string())?;
        let entry = terms.entry(id.clone()).or_default();
        let revision = entry.begin();
        (entry.clone(), revision)
    };
    let restart = current.query.as_deref() != Some(query.as_str());
    let outcome = super::browser_native::run(
        &browser,
        "find",
        &query,
        backwards,
        restart,
        &current.session,
    )
    .await;
    let (result, _) = match outcome {
        Ok(result) => {
            if let Some(entry) = state
                .find_terms
                .lock()
                .map_err(|e| e.to_string())?
                .get_mut(&id)
            {
                entry.complete(revision, Some(query));
            }
            result
        }
        Err(error) => {
            if let Some(entry) = state
                .find_terms
                .lock()
                .map_err(|e| e.to_string())?
                .get_mut(&id)
            {
                entry.complete(revision, None);
            }
            return Err(error);
        }
    };
    Ok(result
        .get("found")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false))
}
#[tauri::command]
pub async fn browser_preview(view: Webview, id: String) -> Result<tauri::ipc::Response, String> {
    caller(&view)?;
    let browser = view
        .app_handle()
        .get_webview(&label(&id)?)
        .ok_or("浏览器标签已关闭")?;
    let session = view.app_handle().state::<Tools>().find_session(&id)?;
    let (_, bytes) =
        super::browser_native::run(&browser, "preview", "", false, false, &session).await?;
    Ok(tauri::ipc::Response::new(bytes.ok_or("网页画面暂不可用")?))
}
#[tauri::command]
pub async fn browser_capture(view: Webview, id: String) -> Result<Option<String>, String> {
    caller(&view)?;
    let state = view.app_handle().state::<Tools>();
    let _guard = state
        .operation
        .try_lock()
        .map_err(|_| "浏览器操作进行中，请稍后再试")?;
    let browser = view
        .app_handle()
        .get_webview(&label(&id)?)
        .ok_or("浏览器标签已关闭")?;
    let (_, bytes) =
        super::browser_native::run(&browser, "capture", "", false, true, &Default::default())
            .await?;
    let bytes = bytes.ok_or("网页截图失败")?;
    if let Some(path) =
        super::browser_downloads::choose_save(view.app_handle(), "网页截图.png", Some("png"))
            .await?
    {
        std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
        Ok(Some(path.to_string_lossy().into_owned()))
    } else {
        Ok(None)
    }
}
#[tauri::command]
pub async fn browser_clear_data(view: Webview, id: String) -> Result<(), String> {
    caller(&view)?;
    let state = view.app_handle().state::<Tools>();
    let _guard = state
        .operation
        .try_lock()
        .map_err(|_| "浏览器操作进行中，请稍后再试")?;
    let browser = view
        .app_handle()
        .get_webview(&label(&id)?)
        .ok_or("浏览器标签已关闭")?;
    #[cfg(target_os = "macos")]
    super::browser_native::run(&browser, "clear", "", false, true, &Default::default()).await?;
    #[cfg(not(target_os = "macos"))]
    browser
        .clear_all_browsing_data()
        .map_err(|e| e.to_string())?;
    for (name, browser) in view.app_handle().webviews() {
        if name.starts_with("browser-") {
            state
                .suppressed
                .lock()
                .map_err(|e| e.to_string())?
                .insert(name, browser.url().map_err(|e| e.to_string())?.to_string());
            browser.reload().map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}
pub(crate) fn close_all(app: &tauri::AppHandle) {
    if let Ok(mut ignored) = app.state::<Tools>().suppressed.lock() {
        ignored.clear();
    }
    if let Ok(mut external) = app.state::<Tools>().external.lock() {
        external.clear();
    }
    for (name, browser) in app.webviews() {
        if name.starts_with("browser-") {
            let _ = browser.close();
        }
    }
}
#[tauri::command]
pub async fn browser_close(view: Webview, id: String) -> Result<(), String> {
    caller(&view)?;
    let name = label(&id)?;
    view.app_handle()
        .state::<Tools>()
        .suppressed
        .lock()
        .map_err(|e| e.to_string())?
        .remove(&name);
    if let Some(previous) = view
        .app_handle()
        .state::<Tools>()
        .find_terms
        .lock()
        .map_err(|e| e.to_string())?
        .remove(&id)
    {
        previous.session.cancel();
    }
    view.app_handle()
        .state::<Tools>()
        .external
        .lock()
        .map_err(|e| e.to_string())?
        .remove(&name);
    if let Some(browser) = view.app_handle().get_webview(&name) {
        browser.close().map_err(|e| e.to_string())?;
    }
    Ok(())
}
#[tauri::command]
pub async fn browser_dismiss_external_app(
    view: Webview,
    id: String,
    token: String,
) -> Result<(), String> {
    caller(&view)?;
    let name = label(&id)?;
    uuid::Uuid::parse_str(&token).map_err(|_| "外部应用确认已失效")?;
    view.app_handle()
        .state::<Tools>()
        .external
        .lock()
        .map_err(|e| e.to_string())?
        .dismiss(&name, &token);
    Ok(())
}
#[tauri::command]
pub async fn browser_open_external_app(
    view: Webview,
    id: String,
    token: String,
) -> Result<(), String> {
    caller(&view)?;
    let name = label(&id)?;
    uuid::Uuid::parse_str(&token).map_err(|_| "外部应用确认已失效")?;
    let _browser = view
        .app_handle()
        .get_webview(&name)
        .ok_or("浏览器标签已关闭")?;
    let (target, target_app) = view
        .app_handle()
        .state::<Tools>()
        .external
        .lock()
        .map_err(|e| e.to_string())?
        .consume(&name, &token, std::time::Instant::now())?;
    #[cfg(target_os = "macos")]
    {
        let resolved = target_app.ok_or("外部应用确认信息不完整，请在页面中重新点击")?;
        let payload = serde_json::json!({
            "url": target.as_str(),
            "appPath": resolved.app_path,
            "bundleId": resolved.bundle_id,
        });
        super::browser_native::run(
            &view,
            "open-app",
            &payload.to_string(),
            false,
            false,
            &Default::default(),
        )
        .await?;
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = target_app;
        let status = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            tokio::process::Command::new("xdg-open")
                .arg(target.as_str())
                .kill_on_drop(true)
                .status(),
        )
        .await
        .map_err(|_| "打开外部应用超时")?
        .map_err(|e| e.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err("无法打开外部应用".into())
        }
    }
}
#[tauri::command]
pub async fn open_external_url(view: Webview, url: String) -> Result<(), String> {
    caller(&view)?;
    let url = parse_url(&url, view.app_handle().config().build.dev_url.as_ref())?;
    view.app_handle()
        .opener()
        .open_url(url.as_str(), None::<&str>)
        .map_err(|e| format!("无法打开系统默认浏览器：{e}"))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    #[test]
    fn page_tools_retain_find_query_and_share_the_tabs_cancellation() {
        let tools = Tools::default();
        let session = tools.find_session("tab").unwrap();
        let request = session.begin();
        let revision = {
            let mut terms = tools.find_terms.lock().unwrap();
            let state = terms.get_mut("tab").unwrap();
            let revision = state.begin();
            state.complete(revision, Some("needle".into()));
            revision
        };

        let retained = tools.find_session("tab").unwrap();
        assert!(request.check().is_ok());
        {
            let terms = tools.find_terms.lock().unwrap();
            let state = terms.get("tab").unwrap();
            assert_eq!(state.query.as_deref(), Some("needle"));
            assert_eq!(state.revision, revision);
        }
        retained.cancel();
        assert!(request.check().is_err());
        let replacement = session.begin();
        retained.cancel();
        assert!(replacement.check().is_err());
    }
    #[cfg(windows)]
    #[test]
    fn current_find_failure_clears_query_without_cancelling_native_cleanup() {
        let mut state = FindState {
            query: Some("needle".into()),
            ..FindState::default()
        };
        let revision = state.begin();
        state.session.begin();
        // Native timeout cleanup owns this token while the command returns Err.
        let cleanup = state.session.begin();
        state.complete(revision, None);
        assert!(state.query.is_none());
        assert!(cleanup.check().is_ok());
    }
    #[cfg(windows)]
    #[test]
    fn old_find_failure_keeps_its_pending_stop_current() {
        let mut state = FindState::default();
        let revision = state.begin();
        let old_start = state.session.begin();
        let reset = state.reset();
        let queued_stop = reset.begin();
        assert!(old_start.check().is_err());
        state.complete(revision, None);
        // This is the production predicate used before native Stop is called.
        assert!(queued_stop.check().is_ok());
        assert!(state.query.is_none());
    }
    #[test]
    fn old_find_completion_preserves_replacement_query() {
        let mut state = FindState::default();
        let old_revision = state.begin();
        state.reset();
        let replacement = state.begin();
        state.complete(replacement, Some("replacement".into()));
        state.complete(old_revision, Some("old query".into()));
        assert_eq!(state.query.as_deref(), Some("replacement"));
        state.complete(old_revision, None);
        assert_eq!(state.query.as_deref(), Some("replacement"));
    }
    #[cfg(windows)]
    #[test]
    fn find_reset_clears_query_and_retains_shared_cancellation_generation() {
        let mut state = FindState {
            query: Some("needle".into()),
            ..FindState::default()
        };
        let old_request = state.session.begin();
        let reset_session = state.reset();
        assert!(state.query.is_none());
        assert_eq!(
            old_request.check().unwrap_err().kind(),
            std::io::ErrorKind::Interrupted
        );
        let reset_request = reset_session.begin();
        let replacement = state.session.begin();
        assert!(reset_request.check().is_err());
        assert!(replacement.check().is_ok());
    }
    #[test]
    fn only_web_urls_without_app_access_or_credentials_are_allowed() {
        let dev = tauri::Url::parse("http://127.0.0.1:1420").unwrap();
        for value in [
            "javascript:alert(1)",
            "file:///tmp/a",
            "tauri://localhost",
            "https://tauri.localhost",
            "http://ipc.localhost",
            "http://127.0.0.1:1420/settings",
            "https://user:pass@example.com",
            "data:text/html,x",
        ] {
            assert!(parse_url(value, Some(&dev)).is_err(), "{value}");
        }
        for value in ["https://example.com/a?q=b#c", "http://localhost:8080"] {
            assert!(parse_url(value, Some(&dev)).is_ok());
        }
        assert!(label("../../main").is_err());
    }

    #[test]
    fn external_app_schemes_allow_deep_links_and_block_internal_or_dangerous_protocols() {
        for blocked in [
            "http://example.com/path",
            "https://example.com/path",
            "ws://example.com/socket",
            "wss://example.com/socket",
            "about:blank",
            "about:srcdoc",
            "javascript:alert(1)",
            "vbscript:msgbox(1)",
            "data:text/html,<h1>spoof</h1>",
            "blob:https://example.com/550e8400-e29b-41d4-a716-446655440000",
            "view-source:https://example.com",
            "tauri://localhost/index.html",
            "ipc://localhost/call",
            "wry://localhost",
            "chrome://settings",
            "devtools://devtools/bundled/inspector.html",
            "file:///Applications/Calculator.app",
            "smb://fileserver.local/share",
            "cifs://fileserver.local/share",
            "afp://fileserver.local/share",
            "nfs://fileserver.local/share",
            "ftp://fileserver.local/pub",
            "sftp://fileserver.local/pub",
            "applescript://com.apple.scripteditor?action=new&script=beep",
            "ssh://git@github.com/org/repo.git",
            "telnet://example.com:23",
            "jar:https://example.com/archive.jar!/index.html",
            "lark://user:secret@applink.feishu.cn/client/op/open",
            "lark://user@applink.feishu.cn/client/op/open",
            "lark:",
        ] {
            let parsed = tauri::Url::parse(blocked).expect(blocked);
            assert!(!external_app_allowed(&parsed), "must block {blocked}");
        }
        let oversized = format!("lark://applink.feishu.cn/client/open?{}", "a".repeat(8192));
        assert!(!external_app_allowed(
            &tauri::Url::parse(&oversized).unwrap()
        ));

        for allowed_scheme in [
            "lark://applink.feishu.cn/client/op/open?ticket=xyz",
            "feishu://client/chat/open?openId=ou_123",
            "wemeet://page/inmeeting?meeting_code=123456",
            "zoommtg://zoom.us/join?confno=123456",
            "slack://channel?team=T1&id=C1",
            "vscode://file/Users/demo/project",
            "mailto:team@example.com?subject=Auth",
            "tel:+8610000",
            "figma://",
        ] {
            let parsed = tauri::Url::parse(allowed_scheme).expect(allowed_scheme);
            assert!(external_app_allowed(&parsed), "must allow {allowed_scheme}");
        }
    }

    #[test]
    fn external_app_store_enforces_single_use_origin_fence_expiry_and_no_bait_and_switch() {
        let mut store = ExternalAppStore::default();
        let tab = "browser-550e8400-e29b-41d4-a716-446655440000";
        let now = std::time::Instant::now();
        let sso_page = tauri::Url::parse("https://passport.feishu.cn/accounts/page/login").unwrap();
        let lark_url = tauri::Url::parse("lark://passport/sso?ticket=first").unwrap();
        let feishu_app = ResolvedExternalApp {
            app_path: "/Applications/Lark.app".into(),
            bundle_id: "com.electron.lark".into(),
        };

        store.init_tab(tab, &sso_page, now);
        assert!(!store.is_visible(tab));
        assert!(!store.note_page_load(tab, &sso_page));
        store.set_visible(tab, true);
        assert!(store.is_visible(tab));

        let captured = store
            .begin_resolve(tab, false, now)
            .expect("initial resolve");
        assert_eq!(captured.request_scope, "https://passport.feishu.cn");
        assert_eq!(captured.site.as_deref(), Some("passport.feishu.cn"));
        assert!(store.begin_resolve(tab, false, now).is_none());

        assert!(store.finish_resolve(
            tab,
            captured.reservation,
            ExternalAppGrant {
                token: "token-1".into(),
                committed_fence: None,
                target_url: lark_url.clone(),
                target_app: Some(feishu_app.clone()),
                expires_at: now + EXTERNAL_APP_GRANT_TTL,
            },
        ));

        // While a prompt is pending, background timers cannot swap or spam it.
        assert!(store.begin_resolve(tab, false, now).is_none());

        // Mismatched tokens fail without consuming the active user prompt.
        assert!(store.consume(tab, "wrong-token", now).is_err());

        // Same-origin SPA route updates preserve the pending grant.
        let spa_next =
            tauri::Url::parse("https://passport.feishu.cn/accounts/page/login?step=2").unwrap();
        assert!(!store.note_page_load(tab, &spa_next));
        let (launched, bound_app) = store
            .consume(tab, "token-1", now)
            .expect("valid single-use confirmation");
        assert_eq!(launched, lark_url);
        assert_eq!(bound_app, Some(feishu_app));

        // Consumed tokens cannot be replayed.
        assert!(store.consume(tab, "token-1", now).is_err());

        // Dismissing unlocks subsequent clicks; expiry and navigation to about:blank/other origins fail closed.
        let r2 = store.begin_resolve(tab, false, now).expect("second click");
        assert!(store.finish_resolve(
            tab,
            r2.reservation,
            ExternalAppGrant {
                token: "token-2".into(),
                committed_fence: None,
                target_url: lark_url.clone(),
                target_app: None,
                expires_at: now + EXTERNAL_APP_GRANT_TTL,
            },
        ));
        store.dismiss(tab, "wrong-token");
        assert!(store.begin_resolve(tab, false, now).is_none());
        store.dismiss(tab, "token-2");

        let r3 = store.begin_resolve(tab, false, now).expect("after dismiss");
        assert!(store.finish_resolve(
            tab,
            r3.reservation,
            ExternalAppGrant {
                token: "token-3".into(),
                committed_fence: None,
                target_url: lark_url.clone(),
                target_app: None,
                expires_at: now + EXTERNAL_APP_GRANT_TTL,
            },
        ));
        assert!(
            store
                .consume(tab, "token-3", now + EXTERNAL_APP_GRANT_TTL)
                .is_err()
        );

        let r4 = store.begin_resolve(tab, false, now).expect("after expiry");
        assert!(store.finish_resolve(
            tab,
            r4.reservation,
            ExternalAppGrant {
                token: "token-4".into(),
                committed_fence: None,
                target_url: lark_url,
                target_app: None,
                expires_at: now + EXTERNAL_APP_GRANT_TTL,
            },
        ));
        let blank = tauri::Url::parse("about:blank").unwrap();
        assert!(store.note_page_load(tab, &blank));
        assert!(store.consume(tab, "token-4", now).is_err());
    }

    #[test]
    fn external_app_store_records_source_at_navigation_time_across_302_redirects() {
        let mut store = ExternalAppStore::default();
        let now = std::time::Instant::now();
        let lark_url = tauri::Url::parse("lark://client/op/open?ticket=302").unwrap();

        // Case 1: Brand-new uncommitted tab opened directly to an AppLink URL that 302-redirects to lark://.
        let tab_new = "browser-11111111-1111-4111-8111-111111111111";
        let applink = tauri::Url::parse("https://applink.feishu.cn/client/op/open").unwrap();
        store.init_tab(tab_new, &applink, now);
        store.note_navigation(tab_new, &applink, now);
        let captured_new = store
            .begin_resolve(tab_new, false, now)
            .expect("uncommitted 302 source");
        assert_eq!(captured_new.site.as_deref(), Some("applink.feishu.cn"));
        assert_eq!(captured_new.request_scope, "https://applink.feishu.cn");
        assert!(store.finish_resolve(
            tab_new,
            captured_new.reservation,
            ExternalAppGrant {
                token: "token-new".into(),
                committed_fence: None,
                target_url: lark_url.clone(),
                target_app: None,
                expires_at: now + EXTERNAL_APP_GRANT_TTL,
            },
        ));
        assert_eq!(
            store
                .consume(tab_new, "token-new", now)
                .expect("confirm on uncommitted 302 tab")
                .0,
            lark_url
        );

        // Case 2: Existing committed page navigates to a cross-origin SSO URL that 302-redirects to lark://
        // and then rolls back its provisional load without committing a new document.
        let tab_existing = "browser-22222222-2222-4222-8222-222222222222";
        let app_page = tauri::Url::parse("https://console.example.com/login").unwrap();
        let sso_redirect = tauri::Url::parse("https://passport.feishu.cn/sso/authorize").unwrap();
        store.init_tab(tab_existing, &app_page, now);
        assert!(!store.note_page_load(tab_existing, &app_page));
        store.note_navigation(tab_existing, &sso_redirect, now);
        let captured_redirect = store
            .begin_resolve(tab_existing, false, now)
            .expect("cross-origin 302 source");
        assert_eq!(
            captured_redirect.site.as_deref(),
            Some("passport.feishu.cn")
        );
        assert_eq!(
            captured_redirect.request_scope,
            "https://passport.feishu.cn"
        );
        assert!(store.finish_resolve(
            tab_existing,
            captured_redirect.reservation,
            ExternalAppGrant {
                token: "token-302".into(),
                committed_fence: None,
                target_url: lark_url.clone(),
                target_app: None,
                expires_at: now + EXTERNAL_APP_GRANT_TTL,
            },
        ));
        assert_eq!(
            store
                .consume(tab_existing, "token-302", now)
                .expect("confirm after cancelled 302 rollback")
                .0,
            lark_url
        );
    }

    #[test]
    fn external_app_store_preserves_cross_origin_iframe_attribution_and_fails_closed_when_unverified()
     {
        assert_eq!(
            resolve_native_source(true, Some("https://Passport.Feishu.cn:443")),
            (
                "https://passport.feishu.cn".into(),
                Some("passport.feishu.cn".into()),
            )
        );
        assert_eq!(
            resolve_native_source(true, Some("http://localhost:8443")),
            (
                "http://localhost:8443".into(),
                Some("localhost:8443".into()),
            )
        );
        assert_eq!(
            resolve_native_source(true, Some("about:blank")),
            ("about:blank".into(), None)
        );
        // Unverified or malformed native sources must never fall back to a guessed tab domain.
        assert_eq!(
            resolve_native_source(false, Some("https://passport.feishu.cn")),
            ("about:blank".into(), None)
        );
        assert_eq!(
            resolve_native_source(false, None),
            ("about:blank".into(), None)
        );
        assert_eq!(
            resolve_native_source(true, None),
            ("about:blank".into(), None)
        );
        assert_eq!(
            resolve_native_source(true, Some("javascript:alert(1)")),
            ("about:blank".into(), None)
        );

        let mut store = ExternalAppStore::default();
        let now = std::time::Instant::now();
        let tab = "browser-33333333-3333-4333-8333-333333333333";
        let host_page = tauri::Url::parse("https://console.example.com/workspace").unwrap();
        let host_poll = tauri::Url::parse("https://console.example.com/workspace?poll=1").unwrap();
        let iframe_top_nav = tauri::Url::parse("https://widget.sso.example/other").unwrap();
        let lark_url = tauri::Url::parse("lark://client/op/open?ticket=iframe").unwrap();

        store.init_tab(tab, &host_page, now);
        assert!(!store.note_page_load(tab, &host_page));

        let captured = store.begin_resolve(tab, false, now).expect("iframe click");
        assert!(store.finish_resolve(
            tab,
            captured.reservation,
            ExternalAppGrant {
                token: "token-iframe".into(),
                committed_fence: None,
                target_url: lark_url.clone(),
                target_app: None,
                expires_at: now + EXTERNAL_APP_GRANT_TTL,
            },
        ));

        // Same-origin top-level route updates keep the cross-origin iframe grant valid.
        assert!(!store.note_page_load(tab, &host_poll));
        assert_eq!(
            store
                .consume(tab, "token-iframe", now)
                .expect("confirm cross-origin iframe grant on host page")
                .0,
            lark_url
        );

        // If the top-level document navigates away (even to the iframe's own origin), invalidate.
        let captured2 = store
            .begin_resolve(tab, false, now)
            .expect("second iframe click");
        assert!(store.finish_resolve(
            tab,
            captured2.reservation,
            ExternalAppGrant {
                token: "token-iframe-2".into(),
                committed_fence: None,
                target_url: lark_url,
                target_app: None,
                expires_at: now + EXTERNAL_APP_GRANT_TTL,
            },
        ));
        assert!(store.note_page_load(tab, &iframe_top_nav));
        assert!(store.consume(tab, "token-iframe-2", now).is_err());

        // An unverified grant on an uncommitted tab invalidates as soon as any page commits.
        let uncommitted_tab = "browser-44444444-4444-4444-8444-444444444444";
        store.init_tab(uncommitted_tab, &host_page, now);
        let uncommitted_captured = store
            .begin_resolve(uncommitted_tab, false, now)
            .expect("uncommitted resolve");
        assert!(uncommitted_captured.frame_verified);
        assert!(store.finish_resolve(
            uncommitted_tab,
            uncommitted_captured.reservation,
            ExternalAppGrant {
                token: "token-unverified".into(),
                committed_fence: None,
                target_url: tauri::Url::parse("lark://client/op/open?ticket=unverified").unwrap(),
                target_app: None,
                expires_at: now + EXTERNAL_APP_GRANT_TTL,
            },
        ));
        assert!(store.note_page_load(uncommitted_tab, &host_page));
        assert!(
            store
                .consume(uncommitted_tab, "token-unverified", now)
                .is_err()
        );

        // If a page commits BEFORE resolve-app finishes on an uncommitted tab (even on the same
        // origin as the initial navigation), the in-flight resolving slot must invalidate so the
        // stale prompt never pops up on top of the newly loaded page.
        let resolving_race_tab = "browser-55555555-5555-4555-8555-555555555555";
        let initial_redirect = tauri::Url::parse("https://console.example.com/sso-start").unwrap();
        store.init_tab(resolving_race_tab, &initial_redirect, now);
        let resolving_captured = store
            .begin_resolve(resolving_race_tab, false, now)
            .expect("resolving before commit");
        assert!(store.note_page_load(resolving_race_tab, &host_page));
        assert!(!store.finish_resolve(
            resolving_race_tab,
            resolving_captured.reservation,
            ExternalAppGrant {
                token: "token-stale-resolving".into(),
                committed_fence: None,
                target_url: tauri::Url::parse("lark://client/op/open?ticket=stale").unwrap(),
                target_app: None,
                expires_at: now + EXTERNAL_APP_GRANT_TTL,
            },
        ));
        assert!(
            store
                .consume(resolving_race_tab, "token-stale-resolving", now)
                .is_err()
        );
    }
}
