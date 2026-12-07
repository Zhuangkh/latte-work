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
    let page_id = id.clone();
    let title_id = id.clone();
    let popup_id = id.clone();
    let popup_app = app.clone();
    let popup_dev = dev.clone();
    let navigation_app = app.clone();
    let builder = WebviewBuilder::new(name, WebviewUrl::External(initial));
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
            // A genuine navigation supersedes a data-clear refresh that failed.
            let tools = navigation_app.state::<Tools>();
            if let Ok(mut ignored) = tools.suppressed.lock() {
                let name = format!("browser-{page_id}");
                if ignored.get(&name).is_some_and(|old| old != url.as_str()) {
                    ignored.remove(&name);
                }
            }
            url.as_str() == "about:blank" || allowed(url, dev.as_ref())
        })
        .on_page_load(move |view, payload| {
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
            }
            tauri::webview::NewWindowResponse::Deny
        })
        .on_download(super::browser_downloads::handle);
    let browser = view
        .window()
        .add_child(
            builder,
            tauri::LogicalPosition::new(bounds.x, bounds.y),
            tauri::LogicalSize::new(bounds.width, bounds.height),
        )
        .map_err(|e| e.to_string())?;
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
    let browser = view
        .app_handle()
        .get_webview(&label(&id)?)
        .ok_or("浏览器标签已关闭")?;
    if let Some(bounds) = bounds {
        bounds.validate()?;
        browser
            .set_bounds(tauri::Rect {
                position: tauri::LogicalPosition::new(bounds.x, bounds.y).into(),
                size: tauri::LogicalSize::new(bounds.width, bounds.height).into(),
            })
            .map_err(|e| e.to_string())?;
        browser.show().map_err(|e| e.to_string())
    } else {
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
    let browser = view
        .app_handle()
        .get_webview(&label(&id)?)
        .ok_or("浏览器标签已关闭")?;
    if matches!(action.as_str(), "navigate" | "back" | "forward" | "reload") {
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
    result.map_err(|e| e.to_string())
}
#[derive(Default)]
pub struct Tools {
    operation: tokio::sync::Mutex<()>,
    suppressed: std::sync::Mutex<std::collections::HashMap<String, String>>,
    find_terms: std::sync::Mutex<std::collections::HashMap<String, FindState>>,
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
    if let Some(browser) = view.app_handle().get_webview(&name) {
        browser.close().map_err(|e| e.to_string())?;
    }
    Ok(())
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
}
