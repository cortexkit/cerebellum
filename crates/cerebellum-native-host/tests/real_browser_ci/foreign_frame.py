"""A second extension that puts its own frame into a page, as a password manager does."""

import contextlib
from http.server import BaseHTTPRequestHandler
import json

from navigation_site import serve


@contextlib.contextmanager
def form_site():
    class Site(BaseHTTPRequestHandler):
        def do_GET(self):
            heading = {"/form": "Page with a foreign frame", "/next": "Page after the foreign frame"}.get(self.path)
            if heading is None:
                self.send_error(404)
                return
            body = f"<!doctype html><title>{heading}</title><h1>{heading}</h1><input>".encode("ascii")
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with serve(Site) as port:
        yield f"http://127.0.0.1:{port}"


def write_extension(folder):
    folder.mkdir()
    (folder / "manifest.json").write_text(json.dumps({
        "manifest_version": 3, "name": "Foreign frame fixture", "version": "1",
        "content_scripts": [{"matches": ["http://127.0.0.1/*"], "js": ["frame.js"]}],
        "web_accessible_resources": [{"resources": ["panel.html"], "matches": ["http://127.0.0.1/*"]}],
    }), encoding="utf-8")
    (folder / "frame.js").write_text("""if (location.pathname === "/form") {
  const frame = document.createElement("iframe");
  frame.src = chrome.runtime.getURL("panel.html");
  document.body.append(frame);
}
""", encoding="utf-8")
    (folder / "panel.html").write_text("<!doctype html><title>Panel</title>", encoding="utf-8")
    return folder


def drive(call, root, exited):
    installed = call("Extensions.loadUnpacked", {"path": str(write_extension(root / "foreign-extension"))}, timeout=20)
    print(f"Installed the foreign frame fixture {installed['id']}", flush=True)
    (root / "foreign-frame-installed").touch()
