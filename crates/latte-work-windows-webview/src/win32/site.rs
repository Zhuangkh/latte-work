use super::{Finish, to_io};
use std::{collections::BTreeSet, io};
use webview2_com::{
    AcceleratorKeyPressedEventHandler, CallDevToolsProtocolMethodCompletedHandler, CoTaskMemPWSTR,
    DevToolsProtocolEventReceivedEventHandler, GetCookiesCompletedHandler,
    Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_KEY_EVENT_KIND, COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN, ICoreWebView2,
        ICoreWebView2_2, ICoreWebView2Controller,
    },
};
use windows::{
    Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT},
    core::{HSTRING, Interface, PWSTR},
};

fn string(
    get: impl FnOnce(*mut PWSTR) -> windows::core::Result<()>,
) -> windows::core::Result<String> {
    let mut ptr = PWSTR::null();
    let result = get(&mut ptr);
    let owned = CoTaskMemPWSTR::from(ptr);
    result.map(|()| owned.to_string())
}
fn source(core: &ICoreWebView2) -> windows::core::Result<String> {
    // SAFETY: WebView2 returns a task-allocated string in the initialized output slot.
    string(|p| unsafe { core.Source(p) })
}
pub fn document(controller: &ICoreWebView2Controller) -> io::Result<(String, String)> {
    // SAFETY: the caller runs on this controller's GUI thread. Both strings become owned before return.
    unsafe {
        let core = controller.CoreWebView2().map_err(to_io)?;
        Ok((
            source(&core).map_err(to_io)?,
            string(|p| core.DocumentTitle(p))
                .map_err(to_io)?
                .chars()
                .take(256)
                .collect(),
        ))
    }
}
pub fn devtools(
    controller: &ICoreWebView2Controller,
    url: &str,
    method: &str,
    params: &str,
    done: impl FnOnce(io::Result<String>) + Send + 'static,
) {
    let finish = Finish::new(done);
    let callback = finish.clone();
    let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, json| {
        callback.call(hr.map_err(to_io).and_then(|()| {
            if json.len() <= 1024 * 1024 {
                Ok(json)
            } else {
                Err(io::Error::other("浏览器响应过大"))
            }
        }));
        Ok(())
    }));
    // SAFETY: source check and method submission run together on the owning UI thread; COM retains the completion handler.
    let result = (|| unsafe {
        let core = controller.CoreWebView2().map_err(to_io)?;
        if source(&core).map_err(to_io)? != url {
            return Err(io::Error::other("页面已变化，请重新查看网站数据"));
        }
        core.CallDevToolsProtocolMethod(&HSTRING::from(method), &HSTRING::from(params), &handler)
            .map_err(to_io)
    })();
    if let Err(e) = result {
        finish.call(Err(e));
    }
}
const SECURITY_EVENT: &str = "Security.visibleSecurityStateChanged";
pub fn security_listener(
    controller: &ICoreWebView2Controller,
    done: impl FnOnce(io::Result<String>) + Send + 'static,
) -> io::Result<i64> {
    let finish = Finish::new(done);
    let handler = DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, event| {
        let result = event
            .ok_or_else(|| io::Error::other("Missing security event"))
            .and_then(|event| {
                // SAFETY: the event arguments are valid for this callback; copy the allocated JSON before returning.
                string(|p| unsafe { event.ParameterObjectAsJson(p) }).map_err(to_io)
            });
        finish.call(result);
        Ok(())
    }));
    let mut token = 0;
    // SAFETY: registration and removal are dispatched to the same controller thread. The receiver retains the handler.
    unsafe {
        controller
            .CoreWebView2()?
            .GetDevToolsProtocolEventReceiver(&HSTRING::from(SECURITY_EVENT))?
            .add_DevToolsProtocolEventReceived(&handler, &mut token)?;
    }
    Ok(token)
}
pub fn remove_security_listener(
    controller: &ICoreWebView2Controller,
    token: i64,
) -> io::Result<()> {
    // SAFETY: token belongs to this controller's receiver for SECURITY_EVENT.
    unsafe {
        controller
            .CoreWebView2()?
            .GetDevToolsProtocolEventReceiver(&HSTRING::from(SECURITY_EVENT))?
            .remove_DevToolsProtocolEventReceived(token)?;
    }
    Ok(())
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CookieKey {
    pub domain: String,
    name: String,
    path: String,
}
pub fn matches_domain(host: &str, domain: &str) -> bool {
    let domain = domain
        .trim_start_matches('.')
        .trim_matches(['[', ']'])
        .to_ascii_lowercase();
    let host = host.trim_matches(['[', ']']).to_ascii_lowercase();
    !domain.is_empty()
        && domain.len() <= 253
        && (host == domain
            || host.strip_suffix(&domain).is_some_and(|prefix| {
                prefix.ends_with('.') && host.parse::<std::net::IpAddr>().is_err()
            }))
}
pub fn cookies(
    controller: &ICoreWebView2Controller,
    url: String,
    host: String,
    delete: Option<BTreeSet<CookieKey>>,
    done: impl FnOnce(io::Result<BTreeSet<CookieKey>>) + Send + 'static,
) {
    let finish = Finish::new(done);
    let callback = finish.clone();
    // SAFETY: all objects stay on the controller STA. GetCookies retains the handler, which owns its core and manager until completion.
    let result = (|| unsafe {
        let core = controller.CoreWebView2()?;
        let manager = core.cast::<ICoreWebView2_2>()?.CookieManager()?;
        let delete_manager = manager.clone();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let handler = GetCookiesCompletedHandler::create(Box::new(move |hr, list| {
            let result = (|| -> io::Result<_> {
                hr.map_err(to_io)?;
                if source(&core)? != url {
                    return Err(io::Error::other("页面或网站数据已变化，请重新查看后再清除"));
                }
                let list =
                    list.ok_or_else(|| io::Error::other("暂时无法读取当前网站数据，请重试"))?;
                let mut count = 0;
                list.Count(&mut count)?;
                if count > 4096 {
                    return Err(io::Error::other("暂时无法读取当前网站数据，请重试"));
                }
                let mut keys = BTreeSet::new();
                let mut selected = Vec::new();
                for i in 0..count {
                    let cookie = list.GetValueAtIndex(i)?;
                    let domain = string(|p| cookie.Domain(p))?;
                    if matches_domain(&host, &domain) {
                        let key = CookieKey {
                            domain,
                            name: string(|p| cookie.Name(p))?,
                            path: string(|p| cookie.Path(p))?,
                        };
                        if delete.as_ref().is_some_and(|scope| scope.contains(&key)) {
                            selected.push(cookie);
                        }
                        keys.insert(key);
                    }
                }
                if delete.is_some() && std::time::Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "浏览器操作超时，请重试",
                    ));
                }
                if selected.len() > 512 {
                    return Err(io::Error::other("网站数据数量较多，暂时无法清除"));
                }
                for cookie in selected {
                    delete_manager.DeleteCookie(&cookie)?;
                }
                Ok(keys)
            })();
            callback.call(result);
            Ok(())
        }));
        manager.GetCookies(&HSTRING::new(), &handler).map_err(to_io)
    })();
    if let Err(e) = result {
        finish.call(Err(e));
    }
}

/// Subscribes to accelerator keydown events on a child browser WebView2
/// controller so Continue's browser shortcuts work even while the embedded page
/// holds focus. The controller owns the handler until the child webview closes.
pub fn browser_shortcut_listener(
    controller: &ICoreWebView2Controller,
    on_shortcut: impl Fn(&'static str) + Send + 'static,
) -> io::Result<()> {
    let handler = AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else {
            return Ok(());
        };
        let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
        let mut key = 0u32;
        // SAFETY: `args` is a live COM event argument valid for this callback on the UI thread.
        unsafe {
            args.KeyEventKind(&mut kind)?;
            if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN {
                return Ok(());
            }
            args.VirtualKey(&mut key)?;
            let ctrl = (GetKeyState(i32::from(VK_CONTROL.0)) as u16 & 0x8000) != 0;
            let alt = (GetKeyState(i32::from(VK_MENU.0)) as u16 & 0x8000) != 0;
            let shift = (GetKeyState(i32::from(VK_SHIFT.0)) as u16 & 0x8000) != 0;
            if let Some(action) = crate::browser_shortcut_action(key, ctrl, alt, shift) {
                args.SetHandled(true)?;
                on_shortcut(action);
            }
        }
        Ok(())
    }));
    let mut token = 0;
    // SAFETY: called on the owning controller's UI thread; WebView2 retains the handler until controller teardown.
    unsafe {
        controller
            .add_AcceleratorKeyPressed(&handler, &mut token)
            .map_err(to_io)?;
    }
    Ok(())
}
