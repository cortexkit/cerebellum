#!/usr/bin/env python3
"""Run the shipped extension, signed host and real listener on a disposable CI runner."""

import base64
import contextlib
import ctypes
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import queue
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time


EXTENSION_ID = "bfmlflnlaflnibiellpjjifdbcifciei"
HOST_NAME = "com.cortexkit.cerebellum"
LISTENER_TEST = "signed_listener_round_trips_with_real_extension"
WINDOWS = sys.platform == "win32"
DIAGNOSTICS = "CK_BRIDGE_CI_HOST_DIAGNOSTICS"


def scan_release(image):
    contents = image.read_bytes()
    for marker in (DIAGNOSTICS, "windows-stdio.json", "parent-refusal.json", "handshake-failure.json"):
        assert marker.encode() not in contents, f"release host contains {marker}"
        assert marker.encode("utf-16-le") not in contents, f"release host contains {marker}"
    print("Non-fixture release host excludes the browser diagnostics path and filenames.", flush=True)


def check_extension_key(extension):
    key = json.loads((extension / "manifest.json").read_text(encoding="utf-8"))["key"]
    digest = hashlib.sha256(base64.b64decode(key, validate=True)).hexdigest()[:32]
    assert digest.translate(str.maketrans("0123456789abcdef", "abcdefghijklmnop")) == EXTENSION_ID


@contextlib.contextmanager
def registration(host, env, manifest):
    with contextlib.ExitStack() as stack:
        if WINDOWS:
            import winreg

            key = rf"Software\Google\Chrome\NativeMessagingHosts\{HOST_NAME}"
            views = (winreg.KEY_WOW64_32KEY, winreg.KEY_WOW64_64KEY)
            for view in views:
                try:
                    with winreg.OpenKey(winreg.HKEY_CURRENT_USER, key, 0, winreg.KEY_READ | view):
                        raise RuntimeError(f"not replacing an existing registration: {key}")
                except FileNotFoundError:
                    pass

            def cleanup():
                for view in views:
                    try:
                        winreg.DeleteKeyEx(winreg.HKEY_CURRENT_USER, key, view)
                    except FileNotFoundError:
                        pass

            stack.callback(cleanup)
        subprocess.run([host, "--register"], env=env, check=True, timeout=15)
        registered = json.loads(manifest.read_text(encoding="utf-8"))
        assert Path(registered["path"]).samefile(host), registered
        assert registered["allowed_origins"] == [f"chrome-extension://{EXTENSION_ID}/"], registered
        assert (registered["type"], registered["name"]) == ("stdio", HOST_NAME), registered
        yield


def cdp_pipe(command, response):
    replies = queue.Queue()
    last_id = 0

    def read_replies():
        buf = b""
        while chunk := response.read1(65536):
            buf += chunk
            while b"\x00" in buf:
                frame, buf = buf.split(b"\x00", 1)
                reply = json.loads(frame)
                if "id" in reply:
                    replies.put(reply)
        replies.put(None)

    threading.Thread(target=read_replies, daemon=True).start()
    def call(method, params, *, timeout=5, session_id=None):
        nonlocal last_id
        last_id += 1
        request = {"id": last_id, "method": method, "params": params}
        if session_id is not None:
            request["sessionId"] = session_id
        command.write(json.dumps(request).encode() + b"\x00")
        command.flush()
        try:
            reply = replies.get(timeout=timeout)
        except queue.Empty as error:
            raise RuntimeError(f"CDP pipe did not answer {method}") from error
        if reply is None:
            raise RuntimeError(f"Chrome closed the CDP pipe during {method}")
        assert reply.get("id") == last_id and "result" in reply, (method, reply)
        return reply["result"]

    return call


def report_linux_pipe(pid, command, response):
    for fd, peer in ((3, command), (4, response)):
        try:
            inherited = os.path.samestat(os.stat(f"/proc/{pid}/fd/{fd}"), os.fstat(peer.fileno()))
            print(f"Chrome PID {pid} fd {fd}: fixture pipe inherited={inherited}", flush=True)
        except OSError as error:
            print(f"Chrome PID {pid} fd {fd}: could not observe (errno={error.errno})", flush=True)


@contextlib.contextmanager
def posix_browser(args, env, stderr, child_ends):
    import fcntl

    actions = [(os.POSIX_SPAWN_DUP2, stderr.fileno(), 2)]
    with contextlib.ExitStack() as stack:
        for destination, source in enumerate(child_ends, 3):
            # Keep remapping sources above Chrome's two fixed descriptors.
            fd = fcntl.fcntl(source, fcntl.F_DUPFD_CLOEXEC, 5)
            stack.callback(os.close, fd)
            actions.append((os.POSIX_SPAWN_DUP2, fd, destination))
        pid = os.posix_spawn(args[0], args, env, file_actions=actions, setpgroup=0)
    try:
        yield pid, lambda: os.waitid(os.P_PID, pid, os.WEXITED | os.WNOHANG | os.WNOWAIT) is not None
    finally:
        with contextlib.suppress(ProcessLookupError):
            os.killpg(pid, signal.SIGTERM)
        deadline = time.monotonic() + 5
        while os.waitpid(pid, os.WNOHANG)[0] == 0:
            if time.monotonic() >= deadline:
                with contextlib.suppress(ProcessLookupError):
                    os.killpg(pid, signal.SIGKILL)
                os.waitpid(pid, 0)
                break
            time.sleep(0.05)


@contextlib.contextmanager
def windows_browser(args, env, stderr, child_ends, stdout=None):
    import msvcrt

    handles = [msvcrt.get_osfhandle(fd) for fd in child_ends]
    startup = subprocess.STARTUPINFO(lpAttributeList={"handle_list": handles})
    args.append(f"--remote-debugging-io-pipes={handles[0]},{handles[1]}")
    try:
        for handle in handles:
            os.set_handle_inheritable(handle, True)
        child = subprocess.Popen(args, env=env, stdout=stdout, stderr=stderr, startupinfo=startup, close_fds=True)
    finally:
        for handle in handles:
            os.set_handle_inheritable(handle, False)
    try:
        yield child.pid, lambda: child.poll() is not None
    finally:
        if child.poll() is None:
            subprocess.run(["taskkill", "/F", "/T", "/PID", str(child.pid)],
                           stdout=subprocess.DEVNULL, timeout=10)
            if child.poll() is None:
                child.kill()
        child.wait(timeout=10)


def wait_for(description, ready, exited, timeout):
    deadline = time.monotonic() + timeout
    while not ready():
        if exited():
            raise RuntimeError(f"process exited while waiting for {description}")
        if time.monotonic() >= deadline:
            raise RuntimeError(f"timed out waiting for {description}")
        time.sleep(0.05)


def assert_windows_stdio(path, pid):
    stdio = json.loads(path.read_text(encoding="utf-8"))
    for direction in ("stdin", "stdout"):
        pipe = stdio[direction]
        assert pipe.get("server_pid") == pid, (direction, pipe, pid)
        pattern = r"(?:\\Device\\NamedPipe\\|\\)?chrome\.nativeMessaging\.[^\\\0]+"
        assert re.fullmatch(pattern, pipe.get("name") or "", re.IGNORECASE), (direction, pipe)


def print_evidence(root):
    for name in ("browser.stderr", "listener.log", "host-step", "server-step",
                 "windows-stdio.json", "parent-refusal.json", "handshake-failure.json",
                 "attachment-response-background", "attachment-response-active"):
        path = root / name
        try:
            with path.open("rb") as file:
                file.seek(max(0, path.stat().st_size - 8192))
                data = file.read().decode("utf-8", errors="replace").strip()
        except FileNotFoundError:
            continue
        if data:
            print(f"{name}:\n{data}", flush=True)


@contextlib.contextmanager
def download_site(root):
    class Site(BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path in ("/background", "/active", "/own"):
                body = b"""<!doctype html><title>Download fixture</title>
<a id="attachment" style="position:absolute;inset:0 auto auto 0;padding:20px"
   href="/attachment/CASE">Download fixture attachment</a>
<script>
(() => {
  const link = document.getElementById("attachment");
  const events = [];
  const lifecycle = [];
  let rafTicks = 0;
  const tick = () => { rafTicks++; requestAnimationFrame(tick); };
  requestAnimationFrame(tick);
  const state = () => ({ focused: document.hasFocus(), visibility: document.visibilityState,
    wasDiscarded: document.wasDiscarded, rafTicks, at: performance.now(),
    paints: performance.getEntriesByType("paint").map(({name, startTime}) => ({name, startTime})) });
  for (const [target, names] of [[window, ["focus", "blur"]], [document, ["visibilitychange", "freeze", "resume"]]]) {
    for (const type of names) target.addEventListener(type, () => lifecycle.push({ type, ...state() }));
  }
  window.__ckFixtureState = state;
  for (const type of ["pointerdown", "mousedown", "click"]) {
    document.addEventListener(type, event => {
      events.push({ type, isTrusted: event.isTrusted, onLink: event.composedPath().includes(link),
        target: event.target.localName, clientX: event.clientX, clientY: event.clientY,
        screenX: event.screenX, screenY: event.screenY,
        button: event.button, buttons: event.buttons, userActivation: navigator.userActivation.isActive,
        focused: document.hasFocus(), visibility: document.visibilityState });
    }, { capture: true, passive: true });
  }
  window.__ckFixtureInput = () => ({ events, lifecycle, linkRect: link.getBoundingClientRect().toJSON(),
    viewport: { width: innerWidth, height: innerHeight, scrollX, scrollY,
      visualWidth: visualViewport.width, visualHeight: visualViewport.height,
      visualScale: visualViewport.scale, visualX: visualViewport.offsetLeft,
      visualY: visualViewport.offsetTop },
    devicePixelRatio, ...state() });
})();
</script>""".replace(b"CASE", self.path[1:].encode("ascii"))
                if self.path == "/own":
                    body = body.replace(b"/attachment/own", b"#own-click")
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
            elif self.path == "/present":
                body = b"<!doctype html><title>Present fixture</title><p>Bring this tab forward.</p>"
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
            elif self.path.startswith("/document-peer?"):
                body = b"<!doctype html><title>Document peer fixture</title>"
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("Cache-Control", "no-store")
            elif self.path in ("/attachment/background", "/attachment/active", "/attachment/guard-overlap"):
                body = b"disposable fixture attachment\n"
                self.send_response(200)
                self.send_header("Content-Type", "application/octet-stream")
                self.send_header("Content-Disposition", 'attachment; filename="click-fixture.txt"')
            else:
                self.send_error(404)
                return
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            if self.path.startswith("/attachment/"):
                case = self.path.rsplit("/", 1)[1]
                (root / f"attachment-response-{case}").write_text("Fixture served the attachment response.\n", encoding="utf-8")

    with ThreadingHTTPServer(("127.0.0.1", 0), Site) as server:
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}/"
        finally:
            server.shutdown()
            worker.join()


def fixture_target(call, kind, url):
    targets = [target["targetId"] for target in call("Target.getTargets", {})["targetInfos"]
               if target["type"] == kind and target["url"] == url]
    assert len(targets) == 1, f"expected one fixture {kind}, found {len(targets)}"
    return targets[0]


def initial_window_ready(call):
    for target in call("Target.getTargets", {})["targetInfos"]:
        if target["type"] == "page" and target["url"] == "about:blank":
            window = call("Browser.getWindowForTarget", {"targetId": target["targetId"]})
            return "windowId" in window
    return False


def attach_target(call, target, *, timeout=5):
    return call("Target.attachToTarget", {"targetId": target, "flatten": True}, timeout=timeout)["sessionId"]


def evaluate(call, session, expression, *, timeout=5):
    evaluation = call("Runtime.evaluate", {"expression": expression, "returnByValue": True, "awaitPromise": True},
                      session_id=session, timeout=timeout)
    assert "exceptionDetails" not in evaluation, evaluation
    return evaluation["result"]["value"]


def report_open_tab_error(call):
    try:
        target = fixture_target(call, "service_worker", f"chrome-extension://{EXTENSION_ID}/service-worker.mjs")
        worker = attach_target(call, target)
        try:
            error = evaluate(call, worker, "globalThis.__ckFixtureOpenTabError ?? null")
            print(f"First fixture open_tab error: {json.dumps(error)}", flush=True)
            try:
                trace = evaluate(call, worker, "globalThis.__ckFixturePopupEpoch ?? null")
                print(f"Fixture popup epoch refusal: {json.dumps(trace, sort_keys=True)}", flush=True)
                report_popup_timing(evaluate(call, worker, "globalThis.__ckFixturePopupEvidence ?? []"))
            except Exception:
                print("Fixture popup epoch diagnostic unavailable", flush=True)
        finally:
            call("Target.detachFromTarget", {"sessionId": worker})
    except Exception as error:
        print(f"Could not read the open_tab diagnostic: {error}", flush=True)


def report_popup_timing(traces):
    for index, trace in enumerate(traces):
        print(f"Fixture popup timing {index}: {json.dumps(trace, sort_keys=True)}", flush=True)


def document_peer_control(call, url):
    worker = attach_target(call, fixture_target(call, "service_worker",
                                                f"chrome-extension://{EXTENSION_ID}/service-worker.mjs"))
    def run(expression):
        return evaluate(call, worker, expression)

    def committed(tab, destination):
        return run(f"""chrome.webNavigation.getAllFrames({{tabId:{tab}}}).then(frames =>
            frames?.find(frame => frame.frameId === 0 && frame.url === {json.dumps(destination)}) ?? null)""")

    def navigate(tab, destination):
        run(f"chrome.tabs.update({tab}, {{url:{json.dumps(destination)}}}).then(() => true)")
        wait_for(f"peer fixture document {destination}", lambda: committed(tab, destination), lambda: False, 5)
        frame = committed(tab, destination)
        assert frame and frame.get("documentId") and not frame.get("errorOccurred"), (destination, frame)
        return frame["documentId"]

    tabs = []
    try:
        wait_for("document-peer extension worker", lambda: run("Boolean(globalThis.__ckFixturePeers)"), lambda: False, 5)
        if WINDOWS:
            traces = run("globalThis.__ckFixturePopupEvidence ?? []")
            report_popup_timing(traces)
            assert traces and any(t["events"] for t in traces), "no guarded click timing evidence"
        seed = run("chrome.tabs.create({url:'about:blank',active:false}).then(tab => tab.id)")
        tabs.append(seed)
        navigate(seed, url + "document-peer?seed")
        grouped = run("globalThis.__ckFixturePeers.tabs.open().then(tab => tab.tabId)")
        tabs.append(grouped)
        for host in ("ck-peer.example.net", "127.0.0.1"):
            known = 0
            base = url.replace("127.0.0.1", host)
            for attempt in range(5):
                document_id = navigate(grouped, base + f"document-peer?sample={attempt}")
                address = run(f"""(async () => {{
                    const instance = globalThis.__ckFixturePeers;
                    await instance.records.get({grouped})?.tail;
                    return instance.address({grouped}, 0, {json.dumps(document_id)}) ?? null;
                }})()""")
                assert address is None or address == "127.0.0.1", (host, address)
                known += address is not None
            print(f"Document peer fixture {host}: {known}/5 known (server 127.0.0.1)", flush=True)
        assert not run(f"globalThis.__ckFixturePeers.records.has({seed})"), "observed an outside fixture tab"
    finally:
        try:
            if tabs:
                run(f"chrome.tabs.remove({json.dumps(tabs)}).then(() => true)")
        finally:
            call("Target.detachFromTarget", {"sessionId": worker})


def attachment_input_readback(call, download_url):
    # Attach the launcher's debugger only after the extension has finished its click.
    session = attach_target(call, fixture_target(call, "page", download_url))
    try:
        return evaluate(call, session, "window.__ckFixtureInput()")
    finally:
        call("Target.detachFromTarget", {"sessionId": session})


def wait_for_active_paint(call, target, sample_expression="window.__ckFixtureState()"):
    def painted(sample):
        return sample["visibility"] == "visible" and any(paint["name"] == "first-paint" for paint in sample["paints"])

    def poll(session):
        deadline = time.monotonic() + 5
        while True:
            sample = evaluate(call, session, sample_expression, timeout=1)
            remaining = deadline - time.monotonic()
            if painted(sample) or remaining <= 0:
                return sample
            time.sleep(min(0.05, remaining))

    started = time.monotonic()
    session = attach_target(call, target, timeout=1)
    try:
        sample = poll(session)
        path = "passive"
        if not painted(sample):
            # Chrome under the X virtual framebuffer can select a tab without
            # drawing it. Resize only the fixture window and still require first-paint.
            window = call("Browser.getWindowForTarget", {"targetId": target}, timeout=1)
            call("Browser.setWindowBounds", {"windowId": window["windowId"],
                                            "bounds": {"width": window["bounds"]["width"] + 1}}, timeout=1)
            path = "nudged"
            sample = poll(session)
        elapsed = time.monotonic() - started
        if not painted(sample):
            raise RuntimeError(f"test Chrome never drew the active fixture page after {elapsed:.2f} s "
                               f"(including a fixture resize): {sample}")
        raf = f"; RAF ticks: {sample['rafTicks']}" if "rafTicks" in sample else ""
        print(f"Fixture active first paint: {path} after {elapsed:.2f} s{raf}", flush=True)
    finally:
        call("Target.detachFromTarget", {"sessionId": session}, timeout=1)


POPUP_PAINT_STATE = """({visibility: document.visibilityState,
    paints: performance.getEntriesByType('paint').map(({name}) => ({name}))})"""


def poll_popup_paint(call, root, base):
    from navigation_site import POPUP_CASES

    for case in POPUP_CASES:
        painted = root / f"popup-{case}-painted"
        if not (root / f"popup-{case}-presented").is_file() or painted.exists():
            continue
        target = fixture_target(call, "page", f"{base}/popup-page-{case}")
        wait_for_active_paint(call, target, POPUP_PAINT_STATE)
        painted.touch(exist_ok=False)


def x11_input_windows(pid):
    # Query the disposable Xvfb server without moving, mapping or focusing a window.
    from ctypes import POINTER, byref, c_char_p, c_int, c_long, c_ubyte, c_uint, c_ulong, c_void_p

    class Attributes(ctypes.Structure):
        _fields_ = [(name, c_int) for name in ("x", "y", "width", "height", "border_width", "depth")] + [
            ("visual", c_void_p), ("root", c_ulong), ("window_class", c_int), ("bit_gravity", c_int),
            ("win_gravity", c_int), ("backing_store", c_int), ("backing_planes", c_ulong),
            ("backing_pixel", c_ulong), ("save_under", c_int), ("colormap", c_ulong),
            ("map_installed", c_int), ("map_state", c_int), ("all_event_masks", c_long),
            ("your_event_mask", c_long), ("do_not_propagate_mask", c_long),
            ("override_redirect", c_int), ("screen", c_void_p),
        ]

    try:
        x11 = ctypes.CDLL("libX11.so.6")
    except OSError as error:
        return {"error": str(error)}

    def api(name, result, *args):
        function = getattr(x11, name)
        function.restype, function.argtypes = result, args
        return function

    open_display = api("XOpenDisplay", c_void_p, c_char_p)
    close_display = api("XCloseDisplay", c_int, c_void_p)
    default_screen = api("XDefaultScreen", c_int, c_void_p)
    default_root = api("XDefaultRootWindow", c_ulong, c_void_p)
    intern = api("XInternAtom", c_ulong, c_void_p, c_char_p, c_int)
    selection = api("XGetSelectionOwner", c_ulong, c_void_p, c_ulong)
    focus = api("XGetInputFocus", c_int, c_void_p, POINTER(c_ulong), POINTER(c_int))
    attributes = api("XGetWindowAttributes", c_int, c_void_p, c_ulong, POINTER(Attributes))
    children_type = POINTER(c_ulong)
    tree = api("XQueryTree", c_int, c_void_p, c_ulong, POINTER(c_ulong), POINTER(c_ulong), POINTER(children_type), POINTER(c_uint))
    get_property = api("XGetWindowProperty", c_int, c_void_p, c_ulong, c_ulong, c_long, c_long, c_int, c_ulong,
                       POINTER(c_ulong), POINTER(c_int), POINTER(c_ulong), POINTER(c_ulong), POINTER(POINTER(c_ubyte)))
    free = api("XFree", c_int, c_void_p)
    set_error = api("XSetErrorHandler", c_void_p, c_void_p)
    # A window can disappear during the tree walk. Let the individual X request fail.
    ignore_error = ctypes.CFUNCTYPE(c_int, c_void_p, c_void_p)(lambda *_: 0)
    display = open_display(None)
    if not display:
        return {"error": "cannot open fixture X display"}
    previous_error = set_error(ctypes.cast(ignore_error, c_void_p))

    def property32(window, name):
        atom = intern(display, name, 1)
        if not atom:
            return None
        kind, form, count, remaining = c_ulong(), c_int(), c_ulong(), c_ulong()
        data = POINTER(c_ubyte)()
        try:
            status = get_property(display, window, atom, 0, 1, 0, 0, byref(kind), byref(form), byref(count), byref(remaining), byref(data))
            if status == 0 and data and form.value == 32 and count.value == 1:
                return ctypes.cast(data, POINTER(c_ulong))[0]
        finally:
            if data:
                free(data)

    def query(window):
        root, parent, children, count = c_ulong(), c_ulong(), children_type(), c_uint()
        try:
            if tree(display, window, byref(root), byref(parent), byref(children), byref(count)):
                return parent.value, list(children[:count.value]) if children else []
            return 0, []
        finally:
            if children:
                free(children)

    try:
        root = default_root(display)
        focused, revert = c_ulong(), c_int()
        focus(display, byref(focused), byref(revert))
        path = set()
        window = focused.value
        while window > 1 and window not in path:
            path.add(window)
            window, _ = query(window)
        owned = []
        pending = query(root)[1]
        while pending:
            window = pending.pop()
            pending.extend(query(window)[1])
            if property32(window, b"_NET_WM_PID") != pid:
                continue
            data = Attributes()
            if attributes(display, window, byref(data)):
                map_state = {0: "unmapped", 1: "unviewable", 2: "viewable"}.get(data.map_state, "unknown")
                owned.append({"window": window, "map_state": map_state, "contains_focus": window in path})
        wm = intern(display, f"WM_S{default_screen(display)}".encode(), 1)
        return {"core_focus": focused.value, "active_window": property32(root, b"_NET_ACTIVE_WINDOW"),
                "wm_selection_owner": selection(display, wm) if wm else 0,
                "ewmh_window_manager": property32(root, b"_NET_SUPPORTING_WM_CHECK"), "chrome_windows": owned}
    finally:
        close_display(display)
        set_error(previous_error)


ARM_INPUT_TRACE = r"""(async (url, activate) => {
  const tabs = (await chrome.tabs.query({})).filter(tab => tab.url === url);
  if (tabs.length !== 1) throw Error(`expected one fixture tab, found ${tabs.length}`);
  let [tab] = tabs;
  // Select only the fixture tab. Do not separately focus the Chrome window.
  if (activate) tab = await chrome.tabs.update(tab.id, {active:true});
  if (tab.url !== url) throw Error("fixture tab navigated during setup");
  const prior = globalThis.__ckFixtureTrace;
  if (prior) {
    chrome.debugger.sendCommand = prior.original;
    chrome.debugger.onEvent.removeListener(prior.listener);
  }
  const original = chrome.debugger.sendCommand;
  const trace = {original, tabId:tab.id, active:tab.active, samples:[], lifecycle:[], paint:[]};
  let root, paintContext, checkedHitAt;
  const send = (target, method, params) => original.call(chrome.debugger, target, method, params);
  trace.listener = (source, method, params) => {
    if (source.tabId === tab.id && !source.sessionId && method === "Page.lifecycleEvent") {
      trace.lifecycle.push({name:params.name, timestamp:params.timestamp, frameId:params.frameId, loaderId:params.loaderId});
    }
  };
  const sample = async (target, phase) => {
    try {
      const { result, exceptionDetails } = await send(target, "Runtime.evaluate", {
        expression: "window.__ckFixtureState()", returnByValue: true
      });
      if (exceptionDetails || !result?.value) throw Error("fixture page state unavailable");
      trace.samples.push({phase, ...result.value});
    } catch (error) {
      trace.samples.push({phase, error:String(error)});
    }
  };
  const wrapped = async (target, method, params) => {
    if (target.tabId !== tab.id || target.sessionId) return send(target, method, params);
    if (method === "Page.getFrameTree") {
      const result = await send(target, method, params);
      const {id: frameId, loaderId} = result.frameTree.frame;
      root = {frameId, loaderId};
      trace.paint.push({step:"frame_tree", ...root});
      return result;
    }
    if (method === "Page.createIsolatedWorld" && params.worldName === "cerebellum-input-paint") {
      paintContext = undefined;
      const entry = {step:"isolated_world", ...root, frameId:params.frameId};
      trace.paint.push(entry);
      try {
        const result = await send(target, method, params);
        paintContext = entry.contextId = result.executionContextId;
        return result;
      } catch (error) {
        entry.error = String(error);
        throw error;
      }
    }
    if (method === "Runtime.evaluate" && paintContext !== undefined && params.contextId === paintContext) {
      const started = performance.now();
      const entry = {step:params.awaitPromise ? "preflight" : "actuation", ...root, contextId:paintContext};
      trace.paint.push(entry);
      try {
        const result = await send(target, method, params);
        entry.painted = result.result?.value;
        entry.exception = result.exceptionDetails?.exception?.description ?? result.exceptionDetails?.text;
        return result;
      } catch (error) {
        entry.error = String(error);
        throw error;
      } finally {
        entry.elapsedMs = Math.round(performance.now() - started);
      }
    }
    if (method === "Emulation.setFocusEmulationEnabled" && params?.enabled === true) {
      const current = await chrome.tabs.get(tab.id);
      if (current.url !== url) throw Error("fixture tab navigated before trace");
      await send(target, "Page.enable", {});
      await send(target, "Page.setLifecycleEventsEnabled", {enabled:true});
      await sample(target, "before_focus_emulation");
      const result = await send(target, method, params);
      await sample(target, "after_focus_emulation");
      return result;
    }
    if (method === "Runtime.callFunctionOn" && params?.functionDeclaration?.startsWith("function(x, y, ...ancestors)")) {
      await sample(target, "before_press");
      const result = await send(target, method, params);
      if (result.result?.value === true) checkedHitAt = performance.now();
      return result;
    }
    if (method === "Input.dispatchMouseEvent" && params?.type === "mousePressed") {
      if (checkedHitAt !== undefined) trace.hitReplyToPressSendMs = performance.now() - checkedHitAt;
    }
    const result = await send(target, method, params);
    if (method === "Input.dispatchMouseEvent" && params?.type === "mouseReleased") {
      await sample(target, "after_release");
    }
    return result;
  };
  chrome.debugger.sendCommand = wrapped;
  if (chrome.debugger.sendCommand !== wrapped) throw Error("fixture could not wrap debugger calls");
  chrome.debugger.onEvent.addListener(trace.listener);
  globalThis.__ckFixtureTrace = trace;
  return {active:tab.active};
})"""


class DownloadInputTrace:
    def __init__(self, call, root, url, pid):
        self.call, self.root, self.url, self.pid = call, root, url, pid
        self.worker = None
        self.completed = set()
        self.errors = []
        self.details = {}
        self.presented = False
        self.guard_overlap_blocked = False

    def observe_windows(self, case, phase):
        windows = x11_input_windows(self.pid)
        self.details.setdefault(case, {})[f"X11 {phase} input"] = windows
        if "error" in windows:
            self.errors.append(f"{case} X11 {phase}")

    def arm(self, case):
        url = self.url + case
        target = fixture_target(self.call, "page", url)
        if self.worker is None:
            target = fixture_target(self.call, "service_worker", f"chrome-extension://{EXTENSION_ID}/service-worker.mjs")
            self.worker = attach_target(self.call, target)
        status = evaluate(self.call, self.worker, f"{ARM_INPUT_TRACE}({json.dumps(url)}, {json.dumps(case == 'active')})")
        assert status["active"] == (case == "active"), (case, status)
        if case == "active":
            # The listener waits at trace-active-ready with its debugger detached.
            wait_for_active_paint(self.call, target)
        self.observe_windows(case, "before")
        (self.root / f"trace-{case}-go").touch(exist_ok=False)

    def collect(self, case):
        # Collect the window state and input observations even without an attachment request.
        try:
            self.observe_windows(case, "after")
            trace = evaluate(self.call, self.worker, "(({active,samples,lifecycle,paint,hitReplyToPressSendMs}) => ({active,samples,lifecycle,paint,hitReplyToPressSendMs}))(globalThis.__ckFixtureTrace)")
            self.details[case]["attached input trace"] = trace
            observed = attachment_input_readback(self.call, self.url + case)
            self.details[case]["DOM input readback"] = observed
            phases = [sample["phase"] for sample in trace["samples"] if "error" not in sample]
            prepared = ["before_focus_emulation", "after_focus_emulation"]
            events = [event["type"] for event in observed["events"] if event["onLink"] and event["isTrusted"]]
            ended = (self.root / f"trace-{case}-ended").read_text(encoding="utf-8")
            if ended == "unpainted":
                assert case == "background" and phases in (prepared, prepared * 2), trace
                assert not observed["events"], observed
                assert not (self.root / f"attachment-response-{case}").exists()
            else:
                assert ended == "clicked" and phases == prepared * 2 + ["before_press", "after_release"], trace
                assert trace["hitReplyToPressSendMs"] >= 0, trace
                assert events == ["pointerdown", "mousedown", "click"], observed
        except (OSError, RuntimeError, AssertionError, KeyError) as error:
            self.errors.append(case)
            self.details.setdefault(case, {})["observation error"] = str(error)
        self.completed.add(case)

    def poll(self):
        for case in ("background", "active"):
            if (self.root / f"trace-{case}-ready").is_file() and not (self.root / f"trace-{case}-go").exists():
                self.arm(case)
            if case not in self.completed and (self.root / f"trace-{case}-ended").is_file():
                self.collect(case)

    def poll_guard_overlap(self):
        if self.guard_overlap_blocked or not (self.root / "opened-popup-delayed").is_file():
            return
        # A previous Agent tab shares the popup opener's hostname, but its
        # attachment is on a different port that the popup plan did not grant.
        # Start a document request from that tab while the popup rules remain armed.
        page = self.url + "active"
        attachment = self.url + "attachment/guard-overlap"
        error = evaluate(self.call, self.worker, """(async (page, attachment) => {
            const tab = (await chrome.tabs.query({})).find(tab => tab.url === page);
            if (!tab) throw new Error("the active download fixture tab is missing");
            const observed = new Promise(resolve => {
                const finish = value => {
                    clearTimeout(timer);
                    chrome.webNavigation.onErrorOccurred.removeListener(onError);
                    resolve(value);
                };
                const onError = info => {
                    if (info.tabId === tab.id && info.frameId === 0 && info.url === attachment) finish(info.error);
                };
                const timer = setTimeout(() => finish(null), 2000);
                chrome.webNavigation.onErrorOccurred.addListener(onError);
            });
            await chrome.scripting.executeScript({target:{tabId:tab.id}, world:"MAIN",
                func:url => { location.assign(url); }, args:[attachment]});
            return observed;
        })""" + f"({json.dumps(page)}, {json.dumps(attachment)})")
        assert error == "net::ERR_BLOCKED_BY_CLIENT", ("cross-tab attachment navigation", error)
        assert not (self.root / "attachment-response-guard-overlap").exists()
        self.guard_overlap_blocked = True

    def poll_present(self):
        ready = self.root / "present-ready"
        go = self.root / "present-go"
        if ready.is_file() and not go.exists():
            url = self.url + "present"
            evaluate(self.call, self.worker, """(async url => {
                let tab;
                const deadline = Date.now() + 2000;
                while (!tab && Date.now() < deadline) {
                    tab = (await chrome.tabs.query({})).find(tab => tab.url === url);
                    if (!tab) await new Promise(resolve => setTimeout(resolve, 20));
                }
                if (!tab || tab.active) throw new Error("present fixture tab must start in the background");
                const calls = [];
                for (const [kind, api] of [["tab", chrome.tabs], ["window", chrome.windows]]) {
                    const update = api.update.bind(api);
                    api.update = async (id, changes) => {
                        const result = await update(id, changes);
                        calls.push([kind, id, changes]);
                        return result;
                    };
                }
                globalThis.__ckPresentFixture = {tab, calls};
                return true;
            })(""" + json.dumps(url) + ")")
            go.touch(exist_ok=False)
        if not self.presented and (self.root / "present-ended").is_file():
            observed = evaluate(self.call, self.worker, """(async () => {
                const {tab, calls} = globalThis.__ckPresentFixture;
                return {calls, tabId:tab.id, windowId:tab.windowId, active:(await chrome.tabs.get(tab.id)).active};
            })()""")
            assert observed["active"] and observed["calls"] == [
                ["tab", observed["tabId"], {"active": True}],
                ["window", observed["windowId"], {"focused": True}],
            ], observed
            print(f"Fixture present activated the tab and called Chrome window focus: {observed}", flush=True)
            self.presented = True

    def dump(self):
        for case, details in self.details.items():
            path = self.root / f"trace-{case}-geometry"
            if path.is_file():
                print(f"Fixture {case} geometry: {path.read_text(encoding='utf-8')}", flush=True)
            for label, datum in details.items():
                print(f"Fixture {case} {label}: {json.dumps(datum, sort_keys=True)}", flush=True)


def own_style_control(call, url, exited):
    # Match browser:own's background target and mouse pair without focus
    # emulation. This link changes only its fragment, so it cannot download.
    target = call("Target.createTarget", {"url": "about:blank", "background": True})["targetId"]
    try:
        session = attach_target(call, target)
        def page(method, params):
            return call(method, params, session_id=session)
        page("Page.enable", {})
        page("Network.enable", {})
        page("Page.navigate", {"url": url + "own"})
        wait_for("own-style fixture document", lambda: evaluate(call, session, "typeof window.__ckFixtureInput === 'function'"), exited, 8)
        page("DOM.enable", {})
        root = page("DOM.getDocument", {"depth": 0})["root"]["nodeId"]
        link = page("DOM.querySelector", {"nodeId": root, "selector": "#attachment"})["nodeId"]
        quad = page("DOM.getContentQuads", {"nodeId": link})["quads"][0]
        x, y = sum(quad[::2]) / 4, sum(quad[1::2]) / 4
        before = evaluate(call, session, "window.__ckFixtureState()")
        for kind in ("mousePressed", "mouseReleased"):
            page("Input.dispatchMouseEvent", {"type": kind, "x": x, "y": y, "button": "left", "clickCount": 1})
        observed = evaluate(call, session, "window.__ckFixtureInput()")
        trusted = [event["type"] for event in observed["events"] if event["isTrusted"] and event["onLink"]]
        if trusted != ["pointerdown", "mousedown", "click"]:
            print(f"Own-style background input not observed: {json.dumps({'before': before, 'after': observed, 'quad': quad})}", flush=True)
    finally:
        call("Target.closeTarget", {"targetId": target})


def exercise(browser, method, root, env, profile, extension, listener, navigation, peer_url):
    download_url = None if WINDOWS else peer_url
    # Serve ck-peer.example.net and 127.0.0.1 from the same disposable local fixture.
    args = [str(browser), f"--user-data-dir={profile}", "--site-per-process",
            "--host-resolver-rules=MAP ck-peer.example.net 127.0.0.1", "--no-proxy-server"]
    if WINDOWS:
        args.extend(["--enable-logging=stderr", "--no-first-run"])
    with contextlib.ExitStack() as stack:
        args.append("--enable-unsafe-extension-debugging")
        if method != "cdp":
            args.append(f"--load-extension={extension}")
        args.append("--remote-debugging-pipe")
        if WINDOWS:
            args.append("about:blank")
        command_read, command_write = os.pipe()
        response_read, response_write = os.pipe()
        child_in = stack.enter_context(os.fdopen(command_read, "rb"))
        child_out = stack.enter_context(os.fdopen(response_write, "wb"))
        command = stack.enter_context(os.fdopen(command_write, "wb"))
        response = stack.enter_context(os.fdopen(response_read, "rb"))
        child_ends = [child_in.fileno(), child_out.fileno()]
        stderr = stack.enter_context((root / "browser.stderr").open("wb"))
        launch = windows_browser if WINDOWS else posix_browser
        pid, exited = stack.enter_context(launch(args, env, stderr, child_ends))
        print(f"Started {browser} PID {pid}; extension install method: {method}", flush=True)
        child_in.close()
        child_out.close()
        call = cdp_pipe(command, response)
        try:
            if not WINDOWS:
                version = call("Browser.getVersion", {}, timeout=15)
                print(f"Linux launcher CDP pipe ready: {version['product']}", flush=True)
            else:
                # The extension can connect before Windows Chrome has a normal
                # window. Its first background tab needs an existing window.
                wait_for("initial Chrome window", lambda: initial_window_ready(call), exited, 15)
            if method == "cdp":
                installed = call("Extensions.loadUnpacked", {"path": str(extension)}, timeout=20)
                assert installed.get("id") == EXTENSION_ID, installed
                print(f"CDP Extensions.loadUnpacked installed {EXTENSION_ID}", flush=True)
        except (OSError, RuntimeError, AssertionError):
            if not WINDOWS:
                report_linux_pipe(pid, command, response)
            raise
        # The shipped service worker opens its port when it starts, so Chrome
        # launches the host without any further calls to the debugger.
        refusal = root / "parent-refusal.json"
        trace = None
        if download_url:
            trace = DownloadInputTrace(call, root, download_url, pid)
        base, denied = navigation
        call("Target.createTarget", {"url": f"{base}/person-before-popup", "background": True})

        def finished():
            if refusal.exists() and refusal.stat().st_size:
                raise RuntimeError("native host refused its real browser parent; see parent-refusal.json")
            poll_popup_paint(call, root, base)
            if trace:
                trace.poll()
                trace.poll_present()
                trace.poll_guard_overlap()
            return listener.poll() is not None

        try:
            # Each popup can need two paint waits and the next tab must also
            # wait for the previous input's guard to expire.
            wait_for("signed listener fixture", finished, exited, 120)
            if trace:
                # The listener may leave its last marker between poll() and exit.
                trace.poll()
                trace.poll_present()
                trace.poll_guard_overlap()
                own_style_control(trace.call, trace.url, exited)
            assert listener.returncode == 0, f"signed listener exited with {listener.returncode}"
            assert call is not None, "the navigation fixture needs the launcher's CDP pipe"
            for case in ("main", "frame", "new-tab", "popup-hop"):
                assert (root / f"served-{case}-redirect").exists(), f"no {case} redirect was requested"
                assert not (root / f"blocked-{case}").exists(), f"an unapproved {case} request reached the server"
            assert not (root / "blocked-popup-direct").exists(), "an unapproved direct popup request reached the server"
            assert not (root / "blocked-popup-delayed").exists(), "an unapproved popup reached the server after settle"
            assert (root / "served-popup-earlier").exists(), "the earlier popup never landed on its granted site"
            assert (root / "attempted-popup-earlier").exists(), "the later click did not navigate the earlier popup"
            assert not (root / "blocked-popup-earlier").exists(), "the earlier popup reached an unapproved site"
            from navigation_site import POPUP_CASES

            for case in POPUP_CASES:
                assert (root / f"opened-popup-{case}").exists(), f"the {case} popup was never opened"
            for case in ("meta", "script"):
                assert (root / f"served-popup-{case}").exists(), f"the {case} popup did not reach its granted landing"
                assert not (root / f"blocked-popup-{case}").exists(), f"the {case} popup left its granted landing"
            target = attach_target(call, fixture_target(call, "page", f"{base}/frame-trigger"))
            call("Page.navigate", {"url": f"{denied}/person-control"}, session_id=target)
            wait_for("outside-plan navigation to the same origin", (root / "person-control").exists, exited, 5)
            if trace:
                assert trace.completed == {"background", "active"} and not trace.errors and trace.presented, (trace.completed, trace.errors, trace.presented)
                assert trace.guard_overlap_blocked, "the cross-tab attachment was not tested during the popup guard"
                trace.dump()
            document_peer_control(call, peer_url)
        except Exception:
            if trace:
                trace.dump()
            if WINDOWS:
                report_open_tab_error(call)
            raise
        if WINDOWS:
            assert_windows_stdio(root / "windows-stdio.json", pid)


def replace_fixture_anchor(source, anchor, replacement):
    assert source.count(anchor) == 1, f"extension fixture anchor changed: {anchor}"
    return source.replace(anchor, replacement)


def instrument_popup_epochs(extension):
    # Hook the decisions themselves rather than wrapping Chrome APIs or inferring
    # the refusal site from a stack. Require each anchor to match exactly once.
    trace_import = 'import { popupEpochTrace } from "./popup-epoch-trace.mjs";\n'
    shutil.copyfile(Path(__file__).with_name("popup-epoch-trace.mjs"), extension / "popup-epoch-trace.mjs")
    agent = extension / "agent.mjs"
    source = agent.read_text(encoding="utf-8")
    for anchor, replacement in (
        ("async runCommands(state) {", "async runCommands(state) {\n    popupEpochTrace.begin(state, () => this.epochs.now());"),
        ("for (const [index, planned] of state.plan.commands.entries()) {",
         "for (const [index, planned] of state.plan.commands.entries()) {\n"
         '      popupEpochTrace.phase(state, ["press", "release", "wait"][index]);'),
        ("    await this.waitForClickDownload(state);", '    popupEpochTrace.phase(state, "post_plan");\n    await this.waitForClickDownload(state);'),
        ('            result = await bounded(this.chrome.debugger.sendCommand(target, command.method, command.params), "reply");',
         '            popupEpochTrace.dispatch(state, command.method, command.params, "ordinary_release");\n'
         '            result = await bounded(this.chrome.debugger.sendCommand(target, command.method, command.params), "reply");'),
        ('            await bounded(this.chrome.debugger.sendCommand(target, method, params), "reply");',
         '            popupEpochTrace.dispatch(state, method, params, "cleanup_release");\n'
         '            await bounded(this.chrome.debugger.sendCommand(target, method, params), "reply");'),
    ):
        source = replace_fixture_anchor(source, anchor, replacement)
    sample = "await this.epochs.check(state.tabId, state.plan.interaction_epoch, state.plan.observer_continuity"
    for prefix, stage in (("        if (checkInput) {\n          ", "command_sample"),
                          ('          if (kind === "input") ', "navigation_start_sample"),
                          ("            else {\n              ", "group_rearm_sample")):
        source = replace_fixture_anchor(source, prefix + sample + ");", prefix + sample + f', "{stage}");')
    for condition, stage, cause, count in (
        ("checkInput && this.epochs.record(state.tabId).epoch !== state.plan.interaction_epoch", "after_command_guard", None, False),
        ('kind === "input" && this.epochs.record(state.tabId).epoch !== state.plan.interaction_epoch', "after_navigation_start_guard", None, False),
        ("groupChecks >= 2", "group_hint_recheck", "membership_hint", True),
        ("retryingHint || ((clickTarget || focusBackendNodeId !== undefined) && groupChecks >= 2)", "group_inventory_recheck", "group_inventory", True),
        ("record.epoch !== state.plan.interaction_epoch", "last_epoch_check", None, True),
        ("needsInputBaseline && epoch !== state.plan.interaction_epoch", "post_plan_epoch", None, False),
    ):
        error = 'new Refusal("interaction_epoch_changed")'
        reason = json.dumps(cause) if cause else "this.epochs.records.get(state.tabId)?.cause"
        checks = ", groupChecks" if count else ""
        source = replace_fixture_anchor(source, f"if ({condition}) throw {error};",
                                        f'if ({condition}) throw popupEpochTrace.refusal({error}, state.tabId, "{stage}", {reason}{checks});')
    claim = 'if (this.claims.get(state.tabId) !== state.route) throw new Refusal(clickTarget ? "interaction_epoch_changed" : "tab_not_claimed");'
    source = replace_fixture_anchor(source, claim, claim.replace('throw new Refusal', 'throw popupEpochTrace.refusal(new Refusal').replace(
        ');', '), state.tabId, "last_claim_check", "claim_changed", groupChecks);'))
    agent.write_text(trace_import + source, encoding="utf-8")

    epochs = extension / "epochs.mjs"
    source = epochs.read_text(encoding="utf-8")
    source = replace_fixture_anchor(source, 'let observation;\n      try { observation = await request(); }', '''let observation;
      try {
        const before = this.now();
        observation = await request();
        if (frame.frameId === 0) popupEpochTrace.sample(tabId, before, observation?.observedAt, this.now());
      }''')
    outside = "if (!record.actions.some(action => event.at >= action.start && (action.end === null || event.at < action.end))) {"
    source = replace_fixture_anchor(source, outside,
        'const covered = record.actions.some(action => event.at >= action.start && (action.end === null || event.at < action.end));\n'
        '      popupEpochTrace.event(tabId, inputCause(event.kind, frameId) ?? "input.unknown", event.at, record.actions, covered ? "covered" : "counted");\n'
        '      if (!covered) {')
    source = replace_fixture_anchor(source, 'record.cause = "navigation.main";',
        'record.cause = "navigation.main";\n'
        '      popupEpochTrace.event(tabId, "navigation.main", this.now(), record.actions, "counted");')
    source = replace_fixture_anchor(source, "async check(tabId, expected, continuity)", 'async check(tabId, expected, continuity, stage = "epoch_sample")')
    source = replace_fixture_anchor(source, 'throw new Refusal("interaction_epoch_changed");',
        'throw popupEpochTrace.refusal(new Refusal("interaction_epoch_changed"), tabId, stage, this.records.get(tabId)?.cause);')
    epochs.write_text(trace_import + source, encoding="utf-8")


def prepare_fixture_extension(extension, root, *, windows):
    # The shipped source stays untouched. Expose only the disposable worker's
    # live fixture state over the existing CDP pipe.
    extension = Path(shutil.copytree(extension, root / "fixture-extension"))
    worker = extension / "service-worker.mjs"
    source = worker.read_text(encoding="utf-8")
    start = "if (globalThis.chrome?.runtime?.id) start(globalThis.chrome);"
    fixture_start = "const fixture = start(globalThis.chrome);\nglobalThis.__ckFixturePeers = fixture.peers;"
    if windows:
        instrument_popup_epochs(extension)
        source = 'import { popupEpochTrace } from "./popup-epoch-trace.mjs";\n' + source
        # The wire reply hides unexpected Chrome errors. Keep the first one in
        # the disposable worker and stderr so CI can show it without changing replies.
        fixture_start += """
const refuse = fixture.bridge.refuse.bind(fixture.bridge);
fixture.bridge.refuse = (entry, error) => {
  if (error.reason === "interaction_epoch_changed") {
    globalThis.__ckFixturePopupEpoch = popupEpochTrace.report(entry.state);
  }
  if (entry.state?.plan.action === "open_tab" && !globalThis.__ckFixtureOpenTabError) {
    globalThis.__ckFixtureOpenTabError = {
      name: error.name, message: error.message, reason: error.reason, detail: error.detail, stack: error.stack,
    };
    console.error("First fixture open_tab error:", JSON.stringify(globalThis.__ckFixtureOpenTabError));
  }
  return refuse(entry, error);
};
"""
    worker.write_text(replace_fixture_anchor(source, start, fixture_start), encoding="utf-8")
    return extension


def fixture(browser, method, signer, host_image, listener_image, extension, root):
    from navigation_site import navigation_site

    check_extension_key(extension)
    extension = prepare_fixture_extension(extension, root, windows=WINDOWS)
    cfg = root / "config"
    appdata = root / "local-app-data"
    home = root / "home"
    for directory in (cfg, appdata, home):
        directory.mkdir()
    env = {key: value for key, value in os.environ.items() if not key.startswith("LD_")}
    env.update(HOME=str(home), XDG_CONFIG_HOME=str(cfg), CHROME_CONFIG_HOME=str(cfg),
               LOCALAPPDATA=str(appdata), CK_BRIDGE_CI_COORD=str(root))
    if WINDOWS:
        profile = root / "chrome-profile"
        target = "x86_64-pc-windows-msvc"
        env["CK_BRIDGE_TEST_PIPE"] = rf"\\.\pipe\{root.name}"
        manifest_dir = appdata / "CortexKit" / "cerebellum"
    else:
        # Branded Chrome does not allow CDP on its default data directory.
        profile = root / "chrome-profile" if method == "cdp" else cfg / "chromium"
        target = "x86_64-unknown-linux-gnu"
        (root / "bridge").mkdir(mode=0o700)
        env["CK_BRIDGE_TEST_SOCKET"] = str(root / "bridge" / "bridge.sock")
        manifest_dir = cfg / ("google-chrome" if method == "cdp" else "chromium") / "NativeMessagingHosts"

    suffix = ".exe" if WINDOWS else ""
    host = root / f"ck-cerebellum-native-host{suffix}"
    listener = root / f"signed-listener{suffix}"
    for source, destination, role in ((host_image, host, "host"),
                                      (listener_image, listener, "cerebellum")):
        shutil.copy2(source, destination)
        subprocess.run([signer, "sign", "--test-key", destination, role, target, "ci"],
                       env=env, check=True, timeout=30)

    browser_env = dict(env, CK_BRIDGE_TEST_CHECKPOINT=str(root / "host-step"))
    browser_env[DIAGNOSTICS] = str(root)
    listener_env = dict(env, CK_BRIDGE_TEST_CHECKPOINT=str(root / "server-step"))
    manifest = manifest_dir / f"{HOST_NAME}.json"
    with registration(host, env, manifest), \
            (root / "listener.log").open("wb") as log, \
            navigation_site(root) as navigation, \
            download_site(root) as peer_url:
        listener_env["CK_BRIDGE_CI_NAVIGATION_URL"], listener_env["CK_BRIDGE_CI_NAVIGATION_DENIED"] = navigation
        if not WINDOWS:
            listener_env["CK_BRIDGE_CI_DOWNLOAD_URL"] = peer_url
        if not WINDOWS and method == "cdp":
            # Chrome looks up the native host under the selected data directory.
            profile_manifest = profile / "NativeMessagingHosts" / manifest.name
            profile_manifest.parent.mkdir(parents=True, mode=0o700)
            shutil.copy2(manifest, profile_manifest)
            # Model a profile whose user has already completed Chrome's first
            # run, so an interactive welcome dialog cannot stall startup.
            (profile / "First Run").touch(exist_ok=False)
        args = [listener, "--exact", LISTENER_TEST, "--ignored", "--nocapture"]
        with subprocess.Popen(args, env=listener_env, stdout=log, stderr=subprocess.STDOUT) as child:
            try:
                wait_for("signed listener to bind", (root / "listener-ready").exists,
                         lambda: child.poll() is not None, 15)
                exercise(browser, method, root, browser_env, profile, extension, child, navigation, peer_url)
            finally:
                if child.poll() is None:
                    child.kill()


def relay_windows_debugger_pipe(args):
    import msvcrt

    # Node can use Chrome's fd 3/4 convention on Unix. On Windows, translate
    # the fixture's stdio to the two explicitly inherited Chrome pipe handles.
    msvcrt.setmode(sys.stdin.fileno(), os.O_BINARY)
    msvcrt.setmode(sys.stdout.fileno(), os.O_BINARY)
    exited = threading.Event()

    def forward(source, destination):
        try:
            while chunk := os.read(source, 65536):
                destination.write(chunk)
                destination.flush()
        except BrokenPipeError:
            pass
        finally:
            exited.set()

    chrome_reads, send = os.pipe()
    receive, chrome_writes = os.pipe()
    with contextlib.ExitStack() as stack, contextlib.ExitStack() as inherited:
        for fd in (chrome_reads, chrome_writes):
            inherited.callback(os.close, fd)
        response = stack.enter_context(os.fdopen(receive, "rb", buffering=0))
        command = stack.enter_context(os.fdopen(send, "wb"))
        with windows_browser(args, os.environ, sys.stderr, [chrome_reads, chrome_writes], stdout=sys.stderr) as (_, stopped):
            inherited.close()
            for source, destination in [(sys.stdin.fileno(), command), (response.fileno(), sys.stdout.buffer)]:
                threading.Thread(target=forward, args=(source, destination), daemon=True).start()
            while not exited.wait(0.1) and not stopped():
                pass


def main(args):
    if len(args) == 2 and args[0] == "--scan-release":
        scan_release(Path(args[1]))
        return
    if os.environ.get("GITHUB_ACTIONS") != "true" or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        raise RuntimeError("run this fixture only on a disposable GitHub-hosted runner")
    if WINDOWS and args and args[0] == "--relay-debugger-pipe":
        relay_windows_debugger_pipe(args[1:])
        return
    method, *paths = args
    browser, signer, host, listener, extension = map(Path, paths)
    assert method in ("cdp", "load-extension")
    if not WINDOWS:
        assert os.geteuid() != 0 and os.environ.get("DISPLAY"), "use an unprivileged user under Xvfb"
    base = os.environ["RUNNER_TEMP"] if WINDOWS else "/tmp"
    root = Path(tempfile.mkdtemp(prefix="ck-real-", dir=base))
    try:
        fixture(browser, method, signer, host, listener, extension, root)
    except Exception:
        print_evidence(root)
        raise
    finally:
        remove_scratch(root)


def remove_scratch(root):
    # Waiting for Chrome's main process isn't enough on Windows: helper
    # processes that taskkill /T is still ending can hold profile files open
    # for a moment (a sharing violation), or remove their own files while the
    # walk is running (file not found). Skip files that are already gone, and
    # retry locked ones for a bounded time; still fail if they stay locked.
    def skip_missing(function, path, error):
        if not isinstance(error, FileNotFoundError):
            raise error

    # `onexc` exists from Python 3.12; the Debian container runs an older one.
    if sys.version_info >= (3, 12):
        handler = {"onexc": skip_missing}
    else:
        handler = {"onerror": lambda function, path, info: skip_missing(function, path, info[1])}
    deadline = time.monotonic() + 15
    while True:
        try:
            shutil.rmtree(root, **handler)
            return
        except PermissionError:
            if not WINDOWS or time.monotonic() >= deadline:
                raise
            time.sleep(0.25)


if __name__ == "__main__":
    main(sys.argv[1:])
