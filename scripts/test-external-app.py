#!/usr/bin/env python3
"""Verify macOS external-application URL resolution, app binding, >8 KiB bounds, cross-origin iframes and 302 redirects."""
import http.server
from pathlib import Path
import socket
import subprocess
import tempfile
import threading
import time
import urllib.parse

root = Path(__file__).resolve().parent.parent
stop_hang = threading.Event()


class ExternalAppFixtureHandler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def _send_html(self, body: str):
        encoded = body.encode('utf-8')
        try:
            self.send_response(200)
            self.send_header('Content-Type', 'text/html; charset=utf-8')
            self.send_header('Content-Length', str(len(encoded)))
            self.end_headers()
            self.wfile.write(encoded)
        except (BrokenPipeError, ConnectionResetError):
            pass

    def do_GET(self):
        parsed = urllib.parse.urlsplit(self.path)
        params = urllib.parse.parse_qs(parsed.query)
        child = params.get('child', [''])[0]
        peer = params.get('peer', [''])[0]
        case = params.get('case', ['redirect302'])[0]

        if parsed.path == '/sso-redirect':
            delay_ms = int(params.get('delay_ms', ['0'])[0])
            if delay_ms > 0:
                time.sleep(min(delay_ms, 1000) / 1000.0)
            self.send_response(302)
            self.send_header('Location', f'latte-unregistered-9cff5fa3://sso?case={case}')
            self.end_headers()
            return
        if parsed.path == '/hop-redirect':
            next_url = params.get('next', [''])[0]
            self.send_response(302)
            self.send_header('Location', next_url)
            self.end_headers()
            return
        if parsed.path == '/hang':
            stop_hang.wait(5.0)
            self._send_html('<!doctype html><p>hang done</p>')
            return
        if parsed.path == '/ok':
            self._send_html('<!doctype html><p>passive cross-origin frame</p>')
            return
        if parsed.path == '/host-iframe-location':
            self._send_html(f'<!doctype html><iframe src="{child}/child-location"></iframe>')
            return
        if parsed.path == '/child-location':
            self._send_html(
                '<!doctype html><script>'
                'setTimeout(() => { window.location.href = "latte-unregistered-9cff5fa3://sso?case=iframe-location"; }, 30);'
                '</script>'
            )
            return
        if parsed.path == '/host-iframe-popup-and-top':
            self._send_html(f'<!doctype html><iframe src="{child}/child-popup-and-top"></iframe>')
            return
        if parsed.path == '/child-popup-and-top':
            self._send_html(
                '<!doctype html><a id="topLink" target="_top" href="latte-unregistered-9cff5fa3://sso?case=iframe-top">top</a>'
                '<script>'
                'window.open("latte-unregistered-9cff5fa3://sso?case=iframe-winopen");'
                'setTimeout(() => { document.getElementById("topLink").click(); }, 30);'
                '</script>'
            )
            return
        if parsed.path == '/host-iframe-302':
            self._send_html(f'<!doctype html><iframe src="{child}/sso-redirect?case=iframe-302"></iframe>')
            return
        if parsed.path == '/host-main-with-cross-iframes':
            self._send_html(
                f'<!doctype html><iframe id="okFrame" src="{child}/ok"></iframe>'
                f'<iframe src="{child}/hang"></iframe>'
                '<a id="mainLink" href="latte-unregistered-9cff5fa3://sso?case=main-after-iframe">open</a>'
                '<script>'
                'document.getElementById("okFrame").addEventListener("load", () => {'
                '  document.getElementById("mainLink").click();'
                '  setTimeout(() => {'
                '    const hidden = document.createElement("iframe");'
                '    hidden.src = "latte-unregistered-9cff5fa3://sso?case=main-hidden-iframe";'
                '    document.body.appendChild(hidden);'
                '  }, 30);'
                '});'
                '</script>'
            )
            return
        if parsed.path == '/host-race':
            self._send_html(
                f'<!doctype html><iframe id="raceFrame" src="{child}/child-race"></iframe>'
                '<a id="hostRace" href="latte-unregistered-9cff5fa3://sso?case=same-url-race">race</a>'
                '<script>'
                'window.addEventListener("message", (ev) => {'
                '  if (ev.data === "child-ready") {'
                '    document.getElementById("hostRace").click();'
                '    document.getElementById("raceFrame").contentWindow.postMessage("go", "*");'
                '  }'
                '});'
                '</script>'
            )
            return
        if parsed.path == '/child-race':
            self._send_html(
                '<!doctype html><script>'
                'window.addEventListener("message", (ev) => {'
                '  if (ev.data === "go") {'
                '    window.location.href = "latte-unregistered-9cff5fa3://sso?case=same-url-race";'
                '  }'
                '});'
                'window.parent.postMessage("child-ready", "*");'
                '</script>'
            )
            return
        if parsed.path == '/host-concurrent-iframe-302':
            hop_next = urllib.parse.quote(f'{peer}/sso-redirect?case=concurrent-multihop-302&delay_ms=20', safe='')
            self._send_html(
                f'<!doctype html>'
                f'<iframe src="{peer}/hang?before"></iframe>'
                f'<iframe src="{child}/sso-redirect?case=concurrent-slow-302&delay_ms=90"></iframe>'
                f'<iframe src="{peer}/ok"></iframe>'
                f'<iframe src="{child}/hop-redirect?next={hop_next}"></iframe>'
                f'<iframe src="{peer}/hang?after"></iframe>'
                f'<script>'
                f'setTimeout(() => {{'
                f'  const late = document.createElement("iframe");'
                f'  late.src = "{peer}/hang?dynamic";'
                f'  document.body.appendChild(late);'
                f'}}, 35);'
                f'</script>'
            )
            return
        if parsed.path == '/host-committed-iframe-concurrent-302':
            encoded_peer = urllib.parse.quote(peer, safe='')
            self._send_html(
                f'<!doctype html>'
                f'<iframe src="{child}/committed-child-to-302?peer={encoded_peer}"></iframe>'
                f'<script>'
                f'setTimeout(() => {{'
                f'  const sibling = document.createElement("iframe");'
                f'  sibling.src = "{child}/hang?sibling";'
                f'  document.body.appendChild(sibling);'
                f'}}, 45);'
                f'</script>'
            )
            return
        if parsed.path == '/committed-child-to-302':
            self._send_html(
                f'<!doctype html><script>'
                f'setTimeout(() => {{'
                f'  window.location.href = "{peer}/sso-redirect?case=committed-iframe-302&delay_ms=70";'
                f'}}, 20);'
                f'</script>'
            )
            return
        self.send_response(404)
        self.end_headers()


class IPv6LoopbackServer(http.server.ThreadingHTTPServer):
    address_family = socket.AF_INET6


server_host = http.server.ThreadingHTTPServer(('127.0.0.1', 0), ExternalAppFixtureHandler)
server_iframe_v4 = http.server.ThreadingHTTPServer(('127.0.0.1', 0), ExternalAppFixtureHandler)
server_peer = http.server.ThreadingHTTPServer(('127.0.0.1', 0), ExternalAppFixtureHandler)
iframe_port = server_iframe_v4.server_port
server_iframe_v6 = None
if socket.has_ipv6:
    try:
        server_iframe_v6 = IPv6LoopbackServer(('::1', iframe_port), ExternalAppFixtureHandler)
    except OSError:
        server_iframe_v6 = None

servers = [server_host, server_iframe_v4, server_peer] + ([server_iframe_v6] if server_iframe_v6 else [])
for srv in servers:
    threading.Thread(target=srv.serve_forever, daemon=True).start()

iframe_origin = f'http://localhost:{iframe_port}' if server_iframe_v6 else f'http://127.0.0.1:{iframe_port}'
peer_origin = f'http://127.0.0.1:{server_peer.server_port}'

try:
    with tempfile.TemporaryDirectory(prefix='latte-external-app-') as directory:
        binary = str(Path(directory) / 'test-external-app')
        subprocess.run(['xcrun', 'clang', '-fobjc-arc', '-Wall', '-Wextra', '-Werror',
                        '-Wno-unused-parameter', '-framework', 'WebKit', '-framework', 'AppKit',
                        str(root / 'apps/desktop/src-tauri/tests/macos_external_app.m'), '-o', binary], check=True)
        subprocess.run([binary, f'http://127.0.0.1:{server_host.server_port}', iframe_origin, peer_origin],
                       check=True, timeout=30)
finally:
    stop_hang.set()
    for srv in servers:
        srv.shutdown()
        srv.server_close()
