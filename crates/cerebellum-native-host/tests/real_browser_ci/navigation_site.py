"""Loopback servers that record which navigation requests reach the network."""

import contextlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import threading


@contextlib.contextmanager
def serve(handler):
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server.server_port
        finally:
            server.shutdown()
            thread.join()


@contextlib.contextmanager
def navigation_site(root):
    class Denied(BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path in ("/blocked-main", "/blocked-frame", "/blocked-new-tab", "/person-control",
                             "/blocked-popup-direct", "/blocked-popup-hop", "/person-during-popup"):
                (root / self.path[1:]).touch()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.end_headers()
            self.wfile.write(b"<!doctype html><title>Fixture destination</title>")

    with serve(Denied) as denied_port:
        denied = f"http://127.0.0.1:{denied_port}"

        class Allowed(BaseHTTPRequestHandler):
            def do_GET(self):
                if self.path in ("/ready-person", "/opened-popup-direct", "/opened-popup-hop"):
                    (root / self.path[1:]).touch()
                    self.send_response(204)
                    self.end_headers()
                    return
                if self.path in ("/main-redirect", "/frame-redirect", "/new-tab-redirect", "/popup-hop-redirect"):
                    case = self.path[1:].removesuffix("-redirect")
                    (root / f"served-{case}-redirect").touch()
                    self.send_response(302)
                    self.send_header("Location", f"{denied}/blocked-{case}")
                    self.end_headers()
                    return
                if self.path == "/frame-trigger":
                    child = f"http://localhost:{self.server.server_port}"
                    # Background tabs can throttle timers past the guard's quiet period.
                    body = f'''<!doctype html><title>Navigation guard fixture</title>
<input aria-label="Start test" onfocus="document.querySelector('iframe').contentWindow.postMessage('go', '{child}')">
<iframe src="{child}/frame-host"></iframe>'''
                elif self.path == "/frame-host":
                    body = """<!doctype html><title>Cross-site fixture frame</title>
<script>addEventListener('message', event => { if (event.data === 'go') location.href = '/frame-redirect'; });</script>"""
                elif self.path == "/person-before-popup":
                    body = f'''<!doctype html><title>Person's existing tab</title>
<script>
const channel = new BroadcastChannel('popup-fixture');
channel.onmessage = () => {{ location.href = '{denied}/person-during-popup'; }};
fetch('/ready-person');
</script>'''
                elif self.path in ("/popup-page-direct", "/popup-page-hop"):
                    case = self.path.rsplit("-", 1)[1]
                    popup = f"{denied}/blocked-popup-direct" if case == "direct" else "/popup-hop-redirect"
                    body = f'''<!doctype html><title>Popup trigger</title>
<button style="position:fixed;left:8px;top:8px;width:144px;height:60px">Open popup</button>
<script>
const channel = new BroadcastChannel('popup-fixture');
document.querySelector('button').onclick = () => {{
  if ('{case}' === 'direct') channel.postMessage('go');
  if (window.open('{popup}')) fetch('/opened-popup-{case}', {{keepalive:true}});
}};
</script>'''
                else:
                    self.send_error(404)
                    return
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.end_headers()
                self.wfile.write(body.encode())

        with serve(Allowed) as allowed_port:
            yield f"http://127.0.0.1:{allowed_port}", denied
