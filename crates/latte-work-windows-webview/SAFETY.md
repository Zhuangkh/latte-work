# Windows WebView2 boundary

`latte-work-windows-webview` is the second project exception to the workspace's
`unsafe_code = "forbid"` rule. It exposes the minimum WebView2 native surface the
desktop browser pane needs for finding text, capturing pixels, reading site information and clearing a confirmed site-data scope.

The crate defaults to `deny(unsafe_code)`; only the private `win32` module is
allowed to use unsafe. `unsafe_op_in_unsafe_fn` and Clippy
`undocumented_unsafe_blocks` remain denied, including inside that module.
Consumers and public APIs are safe Rust. `webview2-com` is pinned to `=0.38.2` to
match the version used by the locked `wry`; a mismatch fails to compile instead
of silently crossing type boundaries.

## Surface

- `find(controller, environment, query, backwards, restart, on_done)` reports one
  `FindOutcome` through `on_done`. `restart` starts a new session; otherwise the
  existing session advances with `FindNext`/`FindPrevious`. Runtimes without
  `ICoreWebView2_28`/`ICoreWebView2Environment15` report `ErrorKind::Unsupported`
  so the caller can use `window.find`.
- `capture` calls `CapturePreview` with the PNG or JPEG format. `IStream::Seek`, `Stat` and `Read` operate on the owned memory stream. The full read must match the reported size, at most 64 MiB for captures and 8 MiB for JPEG previews.
- `execute_script(controller, script, on_done)` returns the JSON-encoded result.
- `document` reads `Source` and `DocumentTitle`. All string out parameters start null. `CoTaskMemPWSTR` copies and frees each WebView2 allocation on success or error.
- `devtools` checks `Source` before `CallDevToolsProtocolMethod` on the same UI thread. The desktop supplies the method and serializes bounded arguments. Results are owned JSON strings. `GetDevToolsProtocolEventReceiver`, `add_DevToolsProtocolEventReceived`, `ParameterObjectAsJson` and `remove_DevToolsProtocolEventReceived` subscribe to the browser security state. The registration token is used only with its originating receiver.
- `cookies` obtains `ICoreWebView2_2::CookieManager` and calls `GetCookies`. Its completion closure owns the manager and webview interfaces on the STA. `Count` bounds enumeration, `GetValueAtIndex` uses strictly in-range indices, and `Name`, `Domain` and `Path` identify cookies without accessing their values. `DeleteCookie` receives only live, retained objects matching an inspected key. Navigation and count checks precede deletion.
- `browser_shortcut_listener` registers an `AcceleratorKeyPressedEventHandler` on a child browser `ICoreWebView2Controller` on its UI thread. Inside the callback it inspects `KeyEventKind`, `VirtualKey`, and synchronous modifier state (`GetKeyState`), marks only matched built-in browser shortcuts handled via `SetHandled(true)`, and forwards a static action string to the caller. The controller retains the handler until the child webview closes.
- One-shot asynchronous operations report through an `Arc<Mutex<Option<_>>>`
  slot, so a synchronous setup failure and a late callback cannot double-report.

## Threading and ownership

All entry points must be called on the thread that created the webview (Tauri's
`with_webview`), because WebView2 hands results back on that thread's message
loop. The desktop therefore registers the completion callback on the main thread
and awaits a oneshot channel afterwards; it never blocks the main thread and
never moves a COM interface to a worker thread.

Borrowed `ICoreWebView2*` interfaces stay valid because the caller keeps the
webview alive for the duration of the call. The callbacks move only owned data
(`String`, `Vec<u8>`, the option slot) plus cloned COM handles used on the same
thread. The in-memory `IStream` is created by the crate and read only inside the
capture completion callback.

## Limits

- The frontend supplies a tab, an operation and bounded arguments. Desktop code chooses DevTools methods, isolated-world expressions and the inspected origin. It never exposes a general DevTools or script command to page content.
- `find` bounds the query to 512 characters; query text and script input are
  copied into `HSTRING` values owned by the call.
- There is no unbounded wait inside the crate: all asynchronous completion is
  expected within the caller's own timeout (the desktop uses 12–15 seconds).
- Runtime availability of the Find interface is not assumed; the unsupported
  path is exercised by callers and must stay explicit.
