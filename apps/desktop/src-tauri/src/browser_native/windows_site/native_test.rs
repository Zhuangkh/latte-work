use super::*;
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tauri::Manager;

#[test]
fn real_webview2_site_info_site_data_and_jpeg_preview() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = Url::parse(&format!("http://{}/page", listener.local_addr().unwrap())).unwrap();
    let finished = Arc::new(AtomicBool::new(false));
    let stop = finished.clone();
    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let mut buf = [0; 4096];
            let n = stream.read(&mut buf).unwrap_or_default();
            let request = String::from_utf8_lossy(&buf[..n]);
            if request.starts_with("GET /icon.svg ") {
                // The native icon request must omit the cookie set by this page.
                let status = if request.to_ascii_lowercase().contains("\r\ncookie:") {
                    "403 Forbidden"
                } else {
                    "200 OK"
                };
                let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\"/>";
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: image/svg+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{svg}",
                    svg.len()
                );
                continue;
            }
            let body = "<title>Parity test</title><link rel=icon href=/icon.svg><script>localStorage.a='a';sessionStorage.b='b';document.cookie='example=1;path=/';</script><p>Example</p>";
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().to_owned();
    let mut context = tauri::generate_context!();
    context.config_mut().app.windows.clear();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let app = tauri::Builder::default()
        .any_thread()
        .setup(move |app| {
            tauri::WebviewWindowBuilder::new(
                app,
                "parity-test",
                tauri::WebviewUrl::External(url.clone()),
            )
            .visible(false)
            .skip_taskbar(true)
            .data_directory(profile)
            .build()?;
            let view = app.get_webview("parity-test").unwrap();
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let result = tokio::time::timeout(Duration::from_secs(35), exercise(&view, &url))
                    .await
                    .map_err(|_| "native browser timed out".to_string())
                    .and_then(|r| r);
                let _ = tx.send(result);
                handle.exit(0);
            });
            Ok(())
        })
        .build(context)
        .unwrap();
    app.run_return(|_, _| {});
    finished.store(true, Ordering::Relaxed);
    server.join().unwrap();
    rx.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
}
async fn exercise(view: &Webview, url: &Url) -> Result<(), String> {
    let session = FindSession::default();
    let mut last_info = Value::Null;
    let deadline = Instant::now() + Duration::from_secs(15);
    let info = loop {
        if let Ok(v) = info(view, true, &session).await
            && v["connection"] == "insecure"
            && v["title"] == "Parity test"
        {
            if v["icon"]
                .as_str()
                .is_some_and(|s| s.starts_with("data:image/svg+xml;base64,"))
            {
                break v;
            }
            last_info = v;
        }
        if Instant::now() >= deadline {
            return Err(format!("missing isolated icon {last_info}"));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    if info["url"] != url.as_str() {
        return Err(format!("unexpected site info {info}"));
    }
    if security(view, url.as_str()).await.is_none() {
        return Err("missing WebView2 security state event".into());
    }
    let query = json!({"host":url.host_str(),"url":url.as_str()}).to_string();
    let grant = data(view, &query, &session).await?;
    for expected in ["Cookies", "LocalStorage", "SessionStorage"] {
        if !grant["types"]
            .as_array()
            .unwrap()
            .contains(&json!(expected))
        {
            return Err(format!("missing {expected}: {grant}"));
        }
    }
    let clear =
        json!({"host":url.host_str(),"url":url.as_str(),"token":grant["token"]}).to_string();
    if data(view, &clear, &session).await? != json!({"url":url.as_str(),"cleared":true}) {
        return Err("unexpected clear response".into());
    }
    if data(view, &clear, &session).await != Err(STALE.into()) {
        return Err("grant reuse accepted".into());
    }
    let after = data(view, &query, &session).await?;
    if after["types"] != json!([]) {
        return Err(format!("site data remained: {after}"));
    }
    let (meta, bytes) = super::super::run(view, "preview", "", false, false, &session).await?;
    if meta != json!({})
        || !bytes
            .as_deref()
            .is_some_and(|b| image::guess_format(b).ok() == Some(image::ImageFormat::Jpeg))
    {
        return Err("invalid native preview".into());
    }
    on_view(view, |p, tx| {
        let _ = tx.send(native::browser_shortcut_listener(&p.controller(), |_| {}));
    })
    .await?;
    Ok(())
}
