#!/usr/bin/env python3
"""Exercise the offline demo in a scratch, headless Chrome 149 or newer."""

import argparse
import base64
from contextlib import ExitStack, contextmanager
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import runpy
import shutil
import ssl
import subprocess
import tempfile
import threading


ROOT = Path(__file__).resolve().parents[1]
PRACTICE = "https://cortexkit.io/extension-demo"
RESULT = "3 cups for Lin in Izmir."


@contextmanager
def practice_site(scratch, openssl):
    body = (ROOT / "extension-demo/index.html").read_bytes()
    script, = (block.split(b"</script>", 1)[0] for block in body.split(b"<script>")[1:])
    script_hash = base64.b64encode(hashlib.sha256(script).digest()).decode()
    key, cert = scratch / "loopback-key.pem", scratch / "loopback-cert.pem"
    subprocess.run([openssl, "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                    "-subj", "/CN=cortexkit.io", "-keyout", key, "-out", cert],
                   check=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, timeout=15)
    pem = subprocess.check_output([openssl, "x509", "-in", cert, "-pubkey", "-noout"], timeout=10)
    der = subprocess.run([openssl, "pkey", "-pubin", "-outform", "DER"], input=pem,
                         check=True, stdout=subprocess.PIPE, timeout=10).stdout
    pin = base64.b64encode(hashlib.sha256(der).digest()).decode()
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(cert, key)
    requested = threading.Event()

    class Site(BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path != "/extension-demo" or self.headers.get("Host") != "cortexkit.io":
                self.send_error(404)
                return
            requested.set()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Security-Policy", f"default-src 'none'; script-src 'sha256-{script_hash}'; style-src 'unsafe-inline'")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, format, *args):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Site) as server:
        server.socket = context.wrap_socket(server.socket, server_side=True)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server.server_port, pin, requested
        finally:
            server.shutdown()
            thread.join()


@contextmanager
def launch(scratch, chrome, port, pin, harness):
    args = [str(chrome), "--headless=new", "--no-first-run", "--disable-background-networking",
            "--disable-dev-shm-usage", "--no-proxy-server", "--enable-unsafe-extension-debugging",
            "--remote-debugging-pipe", f"--user-data-dir={scratch / 'profile'}",
            f"--host-resolver-rules=MAP cortexkit.io 127.0.0.1:{port}, MAP * ~NOTFOUND",
            f"--ignore-certificate-errors-spki-list={pin}", "about:blank"]
    if hasattr(os, "geteuid") and os.geteuid() == 0:
        args.insert(1, "--no-sandbox")
    with ExitStack() as stack:
        command_read, command_write = os.pipe()
        response_read, response_write = os.pipe()
        child_in = stack.enter_context(os.fdopen(command_read, "rb"))
        child_out = stack.enter_context(os.fdopen(response_write, "wb"))
        command = stack.enter_context(os.fdopen(command_write, "wb"))
        response = stack.enter_context(os.fdopen(response_read, "rb"))
        stderr = stack.enter_context((scratch / "browser.stderr").open("wb"))
        start = harness["windows_browser"] if os.name == "nt" else harness["posix_browser"]
        _pid, exited = stack.enter_context(start(args, os.environ, stderr, [child_in.fileno(), child_out.fileno()]))
        child_in.close()
        child_out.close()
        yield harness["cdp_pipe"](command, response), exited


def stage_extension(scratch):
    extension = scratch / "extension"
    shutil.copytree(ROOT / "extension", extension, ignore=shutil.ignore_patterns("tests"))
    manifest = extension / "manifest.json"
    data = json.loads(manifest.read_text(encoding="utf-8"))
    # A disposable id prevents a registered Alfonso native-messaging host from
    # connecting to the test extension. The Chrome-run JS is unchanged.
    data.pop("key")
    manifest.write_text(json.dumps(data), encoding="utf-8")
    assert not (extension / "extension-demo").exists()
    return extension


def exercise(call, exited, wait, extension, requested, pictures):
    def matching(url, kind):
        targets = call("Target.getTargets", {"filter": [{"type": kind}]})["targetInfos"]
        return next((target["targetId"] for target in targets if target["url"] == url), None)

    def target(url, kind="page"):
        wait(url, lambda: matching(url, kind), exited, 20)
        return matching(url, kind)

    def attach(target_id):
        return call("Target.attachToTarget", {"targetId": target_id, "flatten": True})["sessionId"]

    def detach(session):
        call("Target.detachFromTarget", {"sessionId": session})

    def evaluate(session, expression):
        reply = call("Runtime.evaluate", {"expression": expression, "returnByValue": True, "awaitPromise": True}, session_id=session)
        assert "exceptionDetails" not in reply, reply.get("exceptionDetails")
        return reply["result"].get("value")

    def click(session, selector):
        rect = evaluate(session, f"document.querySelector({json.dumps(selector)}).getBoundingClientRect().toJSON()")
        for kind in ("mousePressed", "mouseReleased"):
            call("Input.dispatchMouseEvent", {"type": kind, "x": rect["x"] + rect["width"] / 2,
                 "y": rect["y"] + rect["height"] / 2, "button": "left", "clickCount": 1}, session_id=session)

    def capture(session, *, full=False):
        params = {"format": "png", "fromSurface": True}
        if full:
            size = call("Page.getLayoutMetrics", {}, session_id=session)["cssContentSize"]
            params.update(captureBeyondViewport=True, clip={"x": 0, "y": 0, "width": size["width"],
                          "height": size["height"], "scale": 1})
        return call("Page.captureScreenshot", params, session_id=session)["data"]

    def paired(name, page, panel):
        if not pictures:
            return
        images = [capture(page, full=True), capture(panel, full=True)]
        html = "<!doctype html><body style='display:flex;align-items:flex-start;margin:0;gap:8px;background:#dfe5ef'>" + "".join(
            f"<img style='width:{width}px' src='data:image/png;base64,{image}'>" for image, width in zip(images, (610, 350)))
        url = "data:text/html;base64," + base64.b64encode(html.encode()).decode()
        target_id = call("Target.createTarget", {"url": url})["targetId"]
        combined = attach(target_id)
        wait("the paired screenshots", lambda: evaluate(combined, "document.images.length === 2"), exited, 10)
        height = evaluate(combined, "Promise.all(Array.from(document.images, image => image.decode())).then(() => Math.ceil(Math.max(...Array.from(document.images, image => image.getBoundingClientRect().height))))")
        call("Emulation.setDeviceMetricsOverride", {"width": 968, "height": height, "deviceScaleFactor": 1, "mobile": False}, session_id=combined)
        (pictures / name).write_bytes(base64.b64decode(capture(combined)))
        call("Target.closeTarget", {"targetId": target_id})

    chrome_version = call("Browser.getVersion", {})["product"]
    print(f"Offline demo in {chrome_version}", flush=True)
    extension_id = call("Extensions.loadUnpacked", {"path": str(extension)})["id"]
    origin = f"chrome-extension://{extension_id}/"
    worker = attach(target(origin + "service-worker.mjs", "service_worker"))
    welcome_url = origin + "welcome.html"
    assert not matching(welcome_url, "page"), "an unpacked install must not open the welcome page"
    welcome = attach(call("Target.createTarget", {"url": welcome_url})["targetId"])
    wait("welcome button", lambda: evaluate(welcome, "!!document.querySelector('#try-demo') && document.readyState === 'complete'"), exited, 10)
    assert evaluate(welcome, "document.querySelector('h1').textContent") == "Alfonso isn't on this computer yet"
    if pictures:
        (pictures / "01-welcome.png").write_bytes(base64.b64decode(capture(welcome)))
    evaluate(welcome, "document.querySelector('#try-demo').click()")
    assert not matching(PRACTICE, "page"), "a synthetic DOM click must not open the demo"
    click(welcome, "#try-demo")

    practice = target(PRACTICE)
    page = attach(practice)
    panel = attach(target(origin + "demo.html"))
    wait("loopback practice form", lambda: evaluate(page, "!!document.querySelector('form')"), exited, 10)
    assert requested.is_set(), "Chrome must get the exact practice URL from the loopback fixture"
    step = lambda n: evaluate(panel, f"document.querySelector('li[aria-current=step]') === document.querySelector('li:nth-child({n})') && !!document.querySelector('li[aria-current=step]')")
    wait("the first instruction", lambda: step(1), exited, 10)
    assert evaluate(page, "[...document.querySelectorAll('input')].every(input => !input.value)")
    assert evaluate(worker, "chrome.tabs.query({url: 'https://cortexkit.io/extension-demo'}).then(([tab]) => tab.groupId)") == -1
    call("Extensions.triggerAction", {"id": extension_id, "targetId": target(PRACTICE, "tab")})
    try:
        wait("step 5 after reading, filling and pressing", lambda: step(5), exited, 35)
    except RuntimeError as error:
        panel_state = evaluate(panel, "[...document.querySelectorAll('li')].map(li => [li.className, li.getAttribute('aria-current')])")
        page_state = evaluate(page, "[...document.querySelectorAll('input,output')].map(field => field.value)")
        raise RuntimeError(f"{error}: steps {panel_state}; practice values {page_state}") from error
    assert evaluate(panel, "!document.querySelector('#found').hidden && !document.querySelector('#checked').hidden")
    assert evaluate(page, "[...document.querySelectorAll('input')].map(input => input.value)") == ["Lin", "Izmir", "3"]
    assert evaluate(page, "document.querySelector('output').textContent") == RESULT
    group = evaluate(worker, f"chrome.tabs.query({{url: {json.dumps(PRACTICE)}}}).then(([tab]) => chrome.tabGroups.get(tab.groupId))")
    assert group["title"] == "Fonso", group
    paired("02-practice-and-steps.png", page, panel)

    click(page, "input[name=cups]")
    wait("person input stopped the demo", lambda: step(6), exited, 10)
    assert evaluate(worker, f"chrome.tabs.query({{url: {json.dumps(PRACTICE)}}}).then(([tab]) => tab.groupId)") == group["id"]
    call("Extensions.triggerAction", {"id": extension_id, "targetId": target(PRACTICE, "tab")})
    wait("the return instruction is complete", lambda: evaluate(panel, "document.querySelectorAll('li.done').length === 6"), exited, 20)
    assert evaluate(worker, f"chrome.tabs.query({{url: {json.dumps(PRACTICE)}}}).then(([tab]) => tab.groupId)") == -1
    assert evaluate(page, "document.querySelector('output').textContent") == RESULT
    paired("03-returned.png", page, panel)
    detach(page)
    assert not evaluate(worker, f"chrome.debugger.getTargets().then(targets => targets.some(target => target.url === {json.dumps(PRACTICE)} && target.attached))")
    assert evaluate(worker, "Promise.all([chrome.storage.session.get(), chrome.storage.local.get()]).then(records => !JSON.stringify(records).includes('demo-tab') && !records[1].agentGroupRecord)")
    print("PASS: welcome, handover, read, checked edits, click, person stop and return", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--chrome", type=Path, required=True)
    parser.add_argument("--openssl", default="openssl")
    parser.add_argument("--pictures", type=Path)
    options = parser.parse_args()
    if options.pictures:
        options.pictures.mkdir(parents=True, exist_ok=True)
    harness = runpy.run_path(str(ROOT / "crates/cerebellum-native-host/tests/real_browser_ci/extension-session.py"))
    with tempfile.TemporaryDirectory(prefix="ck-extension-demo-") as temp:
        scratch = Path(temp)
        extension = stage_extension(scratch)
        with practice_site(scratch, options.openssl) as (port, pin, requested):
            with launch(scratch, options.chrome.resolve(strict=True), port, pin, harness) as (call, exited):
                try:
                    exercise(call, exited, harness["wait_for"], extension, requested, options.pictures)
                except Exception:
                    harness["print_evidence"](scratch)
                    raise


if __name__ == "__main__":
    main()
