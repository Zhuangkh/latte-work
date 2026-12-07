use super::{Duration, Url, Value};
use base64::Engine;
use reqwest::{Client, StatusCode, header, redirect::Policy};
use tokio::sync::Semaphore;
static REQUESTS: Semaphore = Semaphore::const_new(4);
const LIMIT: usize = 65536;
fn allowed(url: &Url) -> bool {
    url.as_str().len() <= 8192
        && matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.host_str().is_some_and(|h| {
            !matches!(h.trim_end_matches('.'), "tauri.localhost" | "ipc.localhost")
        })
}
fn redirect(from: &Url, to: &Url, count: usize) -> bool {
    count <= 3 && allowed(to) && (from.scheme() != "https" || to.scheme() == "https")
}
fn mime(value: &str) -> Option<String> {
    let value = value.split(';').next()?.trim().to_ascii_lowercase();
    matches!(
        value.as_str(),
        "image/png"
            | "image/jpeg"
            | "image/gif"
            | "image/webp"
            | "image/x-icon"
            | "image/vnd.microsoft.icon"
            | "image/svg+xml"
    )
    .then_some(value)
}
fn append(body: &mut Vec<u8>, chunk: &[u8]) -> Option<()> {
    if chunk.len() > LIMIT - body.len() {
        return None;
    }
    body.extend_from_slice(chunk);
    Some(())
}
async fn fetch(client: &Client, url: Url) -> Option<String> {
    let mut res = client
        .get(url)
        .header(header::ACCEPT, "image/*")
        .send()
        .await
        .ok()?;
    if res.status() != StatusCode::OK || res.content_length().is_some_and(|n| n > LIMIT as u64) {
        return None;
    }
    let mime = mime(res.headers().get(header::CONTENT_TYPE)?.to_str().ok()?)?;
    let mut data = Vec::new();
    while let Some(chunk) = res.chunk().await.ok()? {
        append(&mut data, &chunk)?;
    }
    if data.is_empty() {
        return None;
    }
    Some(format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(data)
    ))
}
pub(super) async fn load(page: &Url, candidates: &Value) -> Option<String> {
    let _permit = REQUESTS.try_acquire().ok()?;
    if !allowed(page) {
        return None;
    }
    let fallback = page.join("/favicon.ico").ok()?;
    let first = candidates
        .as_array()
        .into_iter()
        .flatten()
        .take(8)
        .filter_map(Value::as_str)
        .filter(|s| s.len() <= 8192)
        .filter_map(|s| page.join(s).ok())
        .find(|u| redirect(page, u, 0) && u != &fallback);
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .read_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(3))
        .referer(false)
        .redirect(Policy::custom(|a| {
            if a.previous()
                .last()
                .is_some_and(|p| redirect(p, a.url(), a.previous().len()))
            {
                a.follow()
            } else {
                a.stop()
            }
        }))
        .build()
        .ok()?;
    tokio::time::timeout(Duration::from_secs(8), async {
        if let Some(first) = first
            && let Some(icon) = fetch(&client, first).await
        {
            return Some(icon);
        }
        fetch(&client, fallback).await
    })
    .await
    .ok()
    .flatten()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn site_info_icon_rejects_privileged_targets_downgrades_redirect_overflow_and_oversize() {
        let page = Url::parse("https://example.test/").unwrap();
        for address in [
            "http://example.test/i",
            "https://user@example.test/i",
            "https://IPC.localhost./i",
            "https://tauri.localhost/i",
            "file:///i",
        ] {
            assert!(!redirect(&page, &Url::parse(address).unwrap(), 1));
        }
        assert!(redirect(&page, &page, 3));
        assert!(!redirect(&page, &page, 4));
        assert!(mime("image/webp; parameter=value").is_some());
        assert!(mime("text/html").is_none());
        let mut data = vec![0; LIMIT - 1];
        assert!(append(&mut data, &[1]).is_some());
        assert!(append(&mut data, &[1]).is_none());
    }
}
