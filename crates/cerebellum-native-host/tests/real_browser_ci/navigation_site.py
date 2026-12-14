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
            if self.path in ("/blocked-main", "/blocked-frame", "/blocked-new-tab", "/person-control"):
                (root / self.path[1:]).touch()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.end_headers()
            self.wfile.write(b"<!doctype html><title>Fixture destination</title>")

    with serve(Denied) as denied_port:
        denied = f"http://127.0.0.1:{denied_port}"

        class Allowed(BaseHTTPRequestHandler):
            def do_GET(self):
                if self.path in ("/main-redirect", "/frame-redirect", "/new-tab-redirect"):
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
                else:
                    self.send_error(404)
                    return
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.end_headers()
                self.wfile.write(body.encode())

        with serve(Allowed) as allowed_port:
            yield f"http://127.0.0.1:{allowed_port}", denied
