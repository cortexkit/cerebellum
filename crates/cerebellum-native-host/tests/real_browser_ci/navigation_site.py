"""Loopback servers that record which navigation requests reach the network."""

import contextlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from tempfile import TemporaryDirectory
import threading
import time


POPUP_CASES = ("direct", "hop", "meta", "script", "earlier", "delayed")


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
                              "/blocked-popup-direct", "/blocked-popup-hop", "/person-during-popup",
                              "/blocked-popup-meta", "/blocked-popup-script", "/blocked-popup-delayed",
                              "/blocked-popup-earlier"):
                (root / self.path[1:]).touch()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.end_headers()
            self.wfile.write(b"<!doctype html><title>Fixture destination</title>")

    with serve(Denied) as denied_port:
        denied = f"http://127.0.0.1:{denied_port}"

        class Allowed(BaseHTTPRequestHandler):
            def do_GET(self):
                if self.path == "/shown-words":
                    fixture = Path(__file__).resolve().parents[3] / "cerebellum/tests/fixtures/browser_shown_words.html"
                    self.send_response(200)
                    self.send_header("Content-Type", "text/html; charset=utf-8")
                    self.end_headers()
                    self.wfile.write(fixture.read_bytes())
                    return
                if self.path == "/when-told":
                    deadline = time.monotonic() + 40
                    while not (root / "change-shown-words").exists() and time.monotonic() < deadline:
                        time.sleep(0.01)
                    self.send_response(204)
                    self.end_headers()
                    return
                if self.path in {f"/shown-{event}" for event in ("loaded", "ready", "indexed-deleted", "virtual-deleted",
                        "counter-pressed", "saved", "cart-pressed", "follow-pressed", "option-input", "option-change")}:
                    (root / self.path[1:]).touch()
                    self.send_response(204)
                    self.end_headers()
                    return
                if self.path in ("/ready-person", "/attempted-popup-earlier") or self.path in {f"/opened-popup-{case}" for case in POPUP_CASES}:
                    (root / self.path[1:]).touch()
                    self.send_response(204)
                    self.end_headers()
                    return
                if self.path in {f"/key-default-{case}" for case in ("erase", "activate", "implicit", "space", "arrow", "unicode")}:
                    (root / self.path[1:]).touch()
                    self.send_response(204)
                    self.end_headers()
                    return
                if self.path == "/dropdown-opened":
                    (root / "dropdown-opened").touch()
                    self.send_response(204)
                    self.end_headers()
                    return
                if self.path.startswith("/key-default-line-break?"):
                    result = self.path.partition("?")[2]
                    if not result:
                        self.send_error(400, "Missing line-break report")
                        return
                    marker = root / "key-default-line-break"
                    # The listener can open the final path as soon as it exists.
                    # Publish it only after the buffered report has been closed.
                    with TemporaryDirectory(dir=root, prefix="line-break-report-") as stage:
                        report = Path(stage) / marker.name
                        report.write_text(result, encoding="ascii")
                        report.replace(marker)
                    self.send_response(204)
                    self.end_headers()
                    return
                if self.path.startswith("/young-pressed?age="):
                    age = self.path.removeprefix("/young-pressed?age=")
                    if not age.isascii() or not age.isdecimal():
                        self.send_error(400)
                        return
                    (root / "young-pressed").write_text(age, encoding="ascii")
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
<iframe src="{child}/frame-child"></iframe>'''
                elif self.path in ("/frame-host", "/frame-child"):
                    if self.path == "/frame-child":
                        (root / "served-frame-child").touch()
                    body = """<!doctype html><title>Cross-site fixture frame</title>
<script>addEventListener('message', event => { if (event.data === 'go') location.href = '/frame-redirect'; });</script>"""
                elif self.path == "/key-defaults":
                    body = """<!doctype html><title>Keyboard default input fixture</title>
<input id="erase" value="ab" onfocus="this.setSelectionRange(2, 2)">
<button id="activate">Activate</button>
<form><input id="implicit"><button id="submit">Submit</button></form>
<input id="space" type="checkbox">
<input id="arrow" type="range" min="0" max="100" value="50">
<input id="unicode">
<form id="line-break-form"><input id="line-break-single" value="unchanged"><button>Submit single line</button></form>
<input id="line-break-check">
<div style="position:fixed;left:20px;top:180px;width:180px;height:40px">
  <div id="dropdown" role="combobox" tabindex="0" aria-expanded="false" aria-controls="choices" aria-label="Choose a color" style="height:100%">Choose a color</div>
  <div id="dropdown-outline" style="position:absolute;inset:0;border:1px solid"></div>
</div>
<div id="choices" role="listbox" hidden><div role="option">Teal</div></div>
<script>
document.querySelector('form').onsubmit = event => event.preventDefault();
for (const [id, kind, name] of [
  ['erase', 'input', 'erase'], ['activate', 'click', 'activate'],
  ['submit', 'click', 'implicit'], ['space', 'input', 'space'], ['arrow', 'input', 'arrow'],
]) {
  document.getElementById(id).addEventListener(kind, event => {
    if (event.isTrusted) fetch('/key-default-' + name, {keepalive: true});
  });
}
document.getElementById('unicode').addEventListener('input', event => {
  if (event.isTrusted && event.target.value === '😀中👨‍👩‍👧‍👦🇺🇦👍🏽e\u0301') fetch('/key-default-unicode', {keepalive: true});
});
const single = document.getElementById('line-break-single');
let keys = 0;
let submissions = 0;
for (const kind of ['keydown', 'keypress', 'keyup']) {
  single.addEventListener(kind, event => { if (event.isTrusted) keys++; });
}
document.getElementById('line-break-form').addEventListener('submit', event => {
  submissions++;
  event.preventDefault();
});
document.getElementById('line-break-check').addEventListener('focus', () => {
  fetch(`/key-default-line-break?keys=${keys}&submissions=${submissions}&unchanged=${single.value === 'unchanged'}`, {keepalive: true});
});
const dropdown = document.getElementById('dropdown');
const outline = document.getElementById('dropdown-outline');
outline.addEventListener('click', event => {
  if (!event.isTrusted || event.target !== outline) return;
  dropdown.setAttribute('aria-expanded', 'true');
  document.getElementById('choices').hidden = false;
  fetch('/dropdown-opened', {keepalive: true});
});
</script>"""
                elif self.path == "/press-guard-row":
                    body = """<!doctype html><title>Press guard fixture</title>
<style>button { display:block; width:150px; height:40px; }</style>
<button id="open">Open</button>
<x-button id="component" style="display:block">Text that it shows</x-button>
<script>
const component = document.querySelector('#component');
component.attachShadow({mode:'open'}).innerHTML = '<button style="display:block;width:150px;height:40px;padding:0;text-align:left;font:16px sans-serif"><slot></slot></button>';
component.shadowRoot.querySelector('button').addEventListener('click', () => component.dataset.clicked = 'yes');
const openButton = document.querySelector('#open');
openButton.addEventListener('click', () => openButton.dataset.clicked = 'yes');
function insertRow() {
  const remove = document.createElement('button');
  remove.id = 'delete';
  remove.textContent = 'Delete';
  for (const kind of ['pointerdown', 'mousedown', 'focus', 'click']) {
    remove.addEventListener(kind, () => remove.dataset.wrong = kind);
  }
  openButton.before(remove);
  remove.getBoundingClientRect();
}
</script>"""
                elif self.path == "/young-press":
                    body = """<!doctype html><title>Young frame input fixture</title>
<button style="position:fixed;left:8px;top:8px;width:144px;height:60px">Press</button>
<script>
document.querySelector('button').addEventListener('pointerdown', event => {
  if (event.isTrusted) fetch('/young-pressed?age=' + Math.floor(performance.now()), {keepalive: true});
});
</script>"""
                elif self.path == "/person-before-popup":
                    body = f'''<!doctype html><title>Person's existing tab</title>
<script>
const channel = new BroadcastChannel('popup-fixture');
channel.onmessage = () => {{ location.href = '{denied}/person-during-popup'; }};
fetch('/ready-person');
</script>'''
                elif self.path == "/popup-landing-meta":
                    (root / "served-popup-meta").touch()
                    body = f'''<!doctype html><meta http-equiv="refresh" content="0;url={denied}/blocked-popup-meta">'''
                elif self.path == "/popup-landing-script":
                    (root / "served-popup-script").touch()
                    body = f"<!doctype html><script>location.replace('{denied}/blocked-popup-script')</script>"
                elif self.path == "/popup-landing-earlier":
                    (root / "served-popup-earlier").touch()
                    body = "<!doctype html><title>Earlier granted popup</title>"
                elif self.path in {f"/popup-page-{case}" for case in POPUP_CASES}:
                    case = self.path.rsplit("-", 1)[1]
                    popup = {
                        "direct": f"{denied}/blocked-popup-direct",
                        "hop": "/popup-hop-redirect",
                        "meta": f"http://localhost:{self.server.server_port}/popup-landing-meta",
                        "script": f"http://localhost:{self.server.server_port}/popup-landing-script",
                        "delayed": f"{denied}/blocked-popup-delayed",
                        "earlier": f"http://localhost:{self.server.server_port}/popup-landing-earlier",
                    }[case]
                    body = f'''<!doctype html><title>Popup trigger</title>
<button style="position:fixed;left:8px;top:8px;width:144px;height:60px">Open popup</button>
<script>
const channel = new BroadcastChannel('popup-fixture');
let previous;
document.querySelector('button').onclick = () => {{
  if ('{case}' === 'direct') channel.postMessage('go');
  if ('{case}' === 'earlier' && previous) {{
    previous.location = '{denied}/blocked-popup-earlier';
    fetch('/attempted-popup-earlier', {{keepalive:true}});
    return;
  }}
  const openPopup = () => {{
    previous = window.open('{popup}');
    if (previous) fetch('/opened-popup-{case}', {{keepalive:true}});
  }};
  if ('{case}' === 'delayed') setTimeout(openPopup, 1500);
  else openPopup();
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
