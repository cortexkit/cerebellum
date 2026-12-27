"""Measure CDP input timestamps and capture-listener ordering on a disposable tab."""

import json
import math
from pathlib import Path
import platform
import re
import shutil
import statistics
import subprocess
import sys
import time


STAMP_AGE_SECONDS = 30
OBSERVED_KINDS = ("pointerdown", "mousedown", "pointerup", "mouseup", "click", "dblclick",
                  "wheel", "keydown", "keypress", "keyup", "beforeinput", "input")
DERIVED_KINDS = {"keypress", "beforeinput", "input", "click"}
SENTINEL = Path(__file__).resolve().parents[4] / "extension" / "sentinel.js"


def stamp_window_ms():
    constant = "MAX_STAMP_WINDOW_MS" if sys.platform == "win32" else "DEFAULT_STAMP_WINDOW_MS"
    source = SENTINEL.read_text(encoding="utf-8")
    match = re.search(rf"^  const {constant} = (\d+);$", source, re.MULTILINE)
    assert match, f"sentinel no longer declares {constant}"
    return int(match[1])


STAMP_TOLERANCE_MS = stamp_window_ms()


def sentinel_edge_offset():
    """An expression that installs the extension sentinel's own edge measurement.

    The sentinel reads Date.now() - performance.now() where Date.now() ticks
    over to the next millisecond. Taking the function from sentinel.js keeps
    the probe measuring exactly what the extension runs.
    """
    source = SENTINEL.read_text(encoding="utf-8")
    start = source.index("  const edgeOffset = () => {")
    end = source.index("\n  };\n", start) + len("\n  };")
    return f"globalThis.inputOriginEdgeOffset = (() => {{\n{source[start:end]}\n  return edgeOffset;\n}})();"


def os_input_control(browser_pid, env):
    tool = "pwsh" if sys.platform == "win32" else "xdotool"
    launcher = shutil.which(tool, path=env.get("PATH"))
    if launcher is None:
        return {"status": "skipped", "reason": f"{tool} is unavailable"}

    def invoke(*args):
        return subprocess.run([launcher, *args], env=env, check=True, capture_output=True, text=True, timeout=20).stdout.strip()

    if sys.platform == "win32":
        script = Path(__file__).with_name("input-origin-sendinput.ps1")
        return json.loads(invoke("-NoProfile", "-NonInteractive", "-File", str(script), "-BrowserProcessId", str(browser_pid)))
    try:
        if invoke("getwindowfocus", "getwindowpid", "%1") != str(browser_pid):
            return {"status": "skipped", "reason": "the probe Chrome process did not own X11 focus"}
        # xdotool sends a key to the focused window. Only send it inside the
        # disposable Xvfb session after confirming Chrome owns that window.
        invoke("key", "a")
        return {"status": "sent"}
    except (OSError, subprocess.SubprocessError) as error:
        return {"status": "skipped", "reason": f"{tool} could not deliver input: {error}",
                "stderr": str(getattr(error, "stderr", ""))[:500]}


def distribution(errors):
    finite = [value for value in errors if value is not None and math.isfinite(value)]
    absolute = sorted(map(abs, finite))
    counts = {"sampleCount": len(finite), "invalidCount": len(errors) - len(finite)}
    if not absolute:
        return counts
    return {**counts, "minErrorMs": min(finite), "maxErrorMs": max(finite),
            "medianAbsoluteErrorMs": statistics.median(absolute),
            "p95AbsoluteErrorMs": absolute[math.ceil(0.95 * len(absolute)) - 1],
            "maxAbsoluteErrorMs": absolute[-1], "withinOneMsCount": sum(value <= 1 for value in absolute),
            "outsideWindowCount": sum(value > STAMP_TOLERANCE_MS for value in absolute)}


def host_platform():
    """Name the runner so conversion errors can be compared across jobs."""
    described = {"system": platform.system(), "release": platform.release(), "machine": platform.machine()}
    if sys.platform.startswith("linux"):
        try:
            described["distribution"] = platform.freedesktop_os_release().get("PRETTY_NAME")
        except (AttributeError, OSError):
            described["distribution"] = None
    return described


def measure(page, evaluate, emit, *, burst, send_os_input=None, assert_results=False):
    observed = set()
    stamps_used = set()
    stamp_errors = {kind: [] for kind in OBSERVED_KINDS}
    converted_errors = {kind: [] for kind in OBSERVED_KINDS}
    edge_errors = {kind: [] for kind in OBSERVED_KINDS}
    derived = []
    failures = []

    def require(condition, case, message):
        if assert_results and not condition:
            failures.append(f"{case}: {message}")

    def sample(name, commands, *, kinds, stamped_kinds=(), same_task=(), focus=None, anchor=None,
               control_for=None, coalescing=False, os_control=False, editor_command=None):
        base_stamp = time.time() - STAMP_AGE_SECONDS
        stamp_count = sum(stamped for _, _, stamped in commands)
        # Leave at least 50 ms between stamps and keep their match windows
        # disjoint. Shift the whole group if the host clock repeats a time
        # already used by another command.
        spacing = max(50, 2 * STAMP_TOLERANCE_MS + 1) / 1000
        offsets = [i * spacing for i in reversed(range(stamp_count))]
        while any(base_stamp - offset in stamps_used for offset in offsets):
            base_stamp -= 0.001
        timestamps = iter(base_stamp - offset for offset in offsets)
        dispatch = []
        stamps = []
        for method, params, stamped in commands:
            if stamped:
                timestamp = next(timestamps)
                params = dict(params, timestamp=timestamp)
                stamps.append({"commandIndex": len(dispatch), "milliseconds": timestamp * 1000})
                stamps_used.add(timestamp)
            dispatch.append((method, params))
        reference = None if control_for is None else control_for * 1000
        if stamps:
            reference = stamps[0]["milliseconds"]
        config = {"focus": focus, "anchorKind": anchor,
                  "referenceStampMs": reference}
        evaluate(f"inputOriginProbe.prepare({json.dumps(config)})")
        os_result = None
        if os_control:
            if send_os_input is None:
                raise RuntimeError("The OS input case needs a native input callback")
            os_result = send_os_input()
        elif coalescing:
            burst(dispatch)
        else:
            for method, params in dispatch:
                page(method, params)
        sent = [{"method": method, "type": params.get("type"), "timestampSeconds": params.get("timestamp")}
                for method, params in dispatch]
        capture = evaluate("inputOriginProbe.collect()")
        seen = {row["kind"] for row in capture["rows"]}
        observed.update(seen)
        result = {"case": name, "commands": sent, "anchorKind": anchor, "referenceStampMs": reference,
                  "missingKinds": [kind for kind in kinds if kind not in seen], **capture}
        if os_result is not None:
            result["osInput"] = os_result
        trusted = [row for row in capture["rows"] if row["trusted"]]
        trusted_kinds = {row["kind"] for row in trusted}
        result["missingTrustedKinds"] = [kind for kind in kinds if kind not in trusted_kinds]
        if control_for is not None:
            result["trustedControlRows"] = len(trusted)
            result["trustedControlsCurrentAndNotNearStamp"] = (
                all(row["closeToNow"] and abs(row["eventEpochMinusStampMs"]) > STAMP_TOLERANCE_MS for row in trusted) if trusted else None)
            if os_result is None or os_result["status"] == "sent":
                require(result["trustedControlsCurrentAndNotNearStamp"] is True, name, "no current trusted control outside the stamp window")
        if os_result is None or os_result["status"] == "sent":
            require(not result["missingTrustedKinds"], name, f"missing trusted kinds: {result['missingTrustedKinds']}")
        for i, row in enumerate(trusted):
            if row["kind"] in stamped_kinds:
                # From revision 34 the extension converts with the live
                # Date.now() - performance.now() offset read at a millisecond
                # edge, so the window applies to that error. Revision 33's
                # performance.timeOrigin and revision 32's floored live offset
                # are still measured for comparison.
                error = row["edgeConvertedErrorMs"]
                stamp_errors[row["kind"]].append(row["eventEpochMinusStampMs"])
                converted_errors[row["kind"]].append(row["markConvertedErrorMs"])
                edge_errors[row["kind"]].append(error)
                require(error is not None and row["timestampMs"] > 0 and abs(error) <= STAMP_TOLERANCE_MS,
                        name, f"{row['kind']} stamp error at the live edge conversion: {error} ms")
            if anchor and row["kind"] in DERIVED_KINDS and not row["startsAnchorWindow"]:
                derived.append({"case": name, "kind": row["kind"], "trustedRowIndex": i,
                                "beforeMessageChannelClear": row["beforeMessageChannelClear"],
                                "beforeAnchorListenerReturn": row["beforeAnchorListenerReturn"]})
        if same_task and assert_results:
            anchor_index = capture["anchorRow"]
            following = capture["rows"][anchor_index + 1:anchor_index + 1 + len(same_task)] if anchor_index is not None else []
            require([row["kind"] for row in following] == list(same_task), name, f"expected adjacent derived events {same_task}")
            for row in following:
                require(row["trusted"] and row["beforeMessageChannelClear"] is True and row["beforeAnchorListenerReturn"] is False,
                        name, f"{row['kind']} did not follow the anchor before the MessageChannel clear")
                if row["kind"] == "click":
                    require(row["detail"] == 0, name, "keyboard click has nonzero detail")
                elif row["kind"] in DERIVED_KINDS or row["kind"] == "dblclick":
                    require(row["closeToNow"], name, f"{row['kind']} did not carry current time")
            if focus == "implicit":
                require([row["kind"] for row in trusted] == list(kinds), name, "unexpected implicit submission event sequence")
                require([(row["kind"], row["targetId"], row.get("inputType")) for row in following] == [
                    ("beforeinput", "implicit", "insertLineBreak"), ("click", "implicit-submit", None),
                ], name, "expected a line-break beforeinput on the field then a click on its default submit button")
        if anchor in ("keydown", "keypress", "keyup"):
            clicks = [row for row in trusted if row["kind"] == "click"]
            if clicks:
                result["keyboardClickClocks"] = ["command_stamp" if row["withinOneMsOfStamp"] else
                                                 "current_time" if row["closeToNow"] else "neither" for row in clicks]
        if editor_command is not None:
            strokes = [row for row in trusted if row["kind"].startswith("key")]
            require(all(row["key"] == "Unidentified" and not row["code"] for row in strokes), name,
                    "the editing command exposed a non-neutral key")
            edits = [row for row in trusted if row["kind"] in ("beforeinput", "input")]
            if same_task:
                input_type, data = ("insertText", "\t") if editor_command == "insertTab" else ("insertLineBreak", None)
                require([row["kind"] for row in trusted] == ["keydown", *same_task], name,
                        "unexpected extra or missing events in a neutral editor command")
                require(all(row["inputType"] == input_type and row["inputData"] == data for row in edits), name,
                        f"expected {input_type} with data {data!r}")
        if coalescing:
            wheels = [row for row in trusted if row["kind"] == "wheel"]
            deltas = [params["deltaY"] for _, params in dispatch]
            for row in wheels:
                row["stampCandidates"] = []
                for stamp in stamps:
                    error = None if row["eventEpochMs"] is None else row["eventEpochMs"] - stamp["milliseconds"]
                    row["stampCandidates"].append(dict(stamp, errorMs=error, withinOneMs=None if error is None else abs(error) <= 1))
            result["coalescing"] = {"commandDeltaY": deltas, "trustedWheelCount": len(wheels),
                                    "oneWheelWithCombinedPixelDelta": len(wheels) == 1 and
                                    wheels[0]["wheel"]["deltaMode"] == 0 and wheels[0]["wheel"]["deltaY"] == sum(deltas)}
            if assert_results:
                require([(row["wheel"]["deltaMode"], row["wheel"]["deltaY"]) for row in wheels] == [(0, delta) for delta in deltas],
                        name, "the two wheels did not arrive separately with their own pixel deltas")
                for row, (_, params) in zip(wheels, dispatch):
                    stamp = params.get("timestamp")
                    if stamp is None:
                        require(row["closeToNow"] and abs(row["eventEpochMinusStampMs"]) > STAMP_TOLERANCE_MS,
                                name, "the unstamped wheel inherited the stamped wheel timestamp")
                    else:
                        error = row["timestampMs"] - (stamp * 1000 - row["performanceTimeOriginMs"])
                        require(row["timestampMs"] > 0 and abs(error) <= STAMP_TOLERANCE_MS,
                                name, f"wheel timestamp did not follow its own command: {error} ms")
        emit("Input origin observation", result)
        return next((params["timestamp"] for _, params in dispatch if "timestamp" in params), None)

    def mouse(kind, **fields):
        return ("Input.dispatchMouseEvent", {"type": kind, "x": 40, "y": 35, **fields}, True)

    def key(kind, code, key_value, virtual_key, **fields):
        return ("Input.dispatchKeyEvent", {"type": kind, "code": code, "key": key_value,
                                           "windowsVirtualKeyCode": virtual_key, **fields}, True)

    for count in (1, 2):
        down = ("pointerdown", "mousedown")
        up = ("pointerup", "mouseup", "click")
        sample(f"mouse-press-{count}", [mouse("mousePressed", button="left", clickCount=count)], kinds=down, stamped_kinds=down)
        sample(f"mouse-release-{count}", [mouse("mouseReleased", button="left", clickCount=count)],
               kinds=(*up, "dblclick") if count == 2 else up, stamped_kinds=up,
               anchor="click", same_task=("dblclick",) if count == 2 else ())
    wheel = mouse("mouseWheel", deltaX=0, deltaY=20)
    wheel_stamp = sample("stamped-wheel", [wheel], kinds=("wheel",), stamped_kinds=("wheel",))
    sample("unstamped-wheel-control", [(wheel[0], wheel[1], False)], kinds=("wheel",), control_for=wheel_stamp)
    first_wheel = mouse("mouseWheel", deltaX=0, deltaY=17)
    next_wheel = mouse("mouseWheel", deltaX=0, deltaY=29)
    sample("burst-stamped-then-unstamped-wheel", [first_wheel, (next_wheel[0], next_wheel[1], False)],
           kinds=("wheel",), coalescing=True)
    sample("burst-two-distinct-stamped-wheels", [first_wheel, next_wheel], kinds=("wheel",), coalescing=True)

    if send_os_input:
        sample("os-key-control", [], focus="edit", kinds=("keydown", "keyup"), control_for=wheel_stamp, os_control=True)
    key_text = ("beforeinput", "input")
    sample("key-down-with-text", [key("keyDown", "KeyA", "a", 65, text="a", unmodifiedText="a")],
           focus="edit", anchor="keypress", kinds=("keydown", "keypress", *key_text), stamped_kinds=("keydown", "keypress"), same_task=key_text)
    sample("key-up-after-text", [key("keyUp", "KeyA", "a", 65)], anchor="keyup", kinds=("keyup",), stamped_kinds=("keyup",))

    insert = ("Input.insertText", {"text": "b"}, False)
    # Do not insert a Runtime.evaluate round trip between these two input
    # commands. The MessageChannel callback can still clear the keydown flag
    # before the renderer receives insertText.
    sample("insert-text-after-stamped-raw-key-down", [key("rawKeyDown", "KeyB", "b", 66), insert],
           focus="edit", anchor="keydown", kinds=("keydown", *key_text), stamped_kinds=("keydown",))
    sample("raw-key-up", [key("keyUp", "KeyB", "b", 66)], anchor="keyup", kinds=("keyup",), stamped_kinds=("keyup",))
    sample("insert-text-without-key", [insert], focus="edit", anchor="beforeinput", kinds=key_text, same_task=("input",))

    for focus, label, code, key_value, virtual_key, text in (
        ("activate", "enter-button", "Enter", "Enter", 13, "\r"),
        ("activate", "space-button", "Space", " ", 32, " "),
        ("toggle", "space-checkbox", "Space", " ", 32, " "),
        ("implicit", "enter-implicit-submit", "Enter", "Enter", 13, "\r"),
    ):
        enter = code == "Enter"
        derived_down = ("beforeinput", "click") if focus == "implicit" else ("click",) if enter else ()
        sample(f"{label}-down", [key("keyDown", code, key_value, virtual_key, text=text, unmodifiedText=text)],
               focus=focus, anchor="keypress" if enter else "keydown", kinds=("keydown", "keypress", *derived_down) if enter else ("keydown",),
               stamped_kinds=("keydown", "keypress"), same_task=derived_down)
        wanted = ("keyup", "click", "input") if focus == "toggle" else ("keyup", "click") if code == "Space" else ("keyup",)
        sample(f"{label}-up", [key("keyUp", code, key_value, virtual_key)], anchor="keyup", kinds=wanted,
               stamped_kinds=("keyup",), same_task=wanted[1:])

    if assert_results:
        evaluate("document.getElementById('edit').value = ''")
        unicode = "😀中👨‍👩‍👧‍👦🇺🇦👍🏽e\u0301"
        for index, scalar in enumerate(unicode):
            sample(f"unicode-char-{index}", [("Input.dispatchKeyEvent", {"type": "char", "text": scalar}, True)],
                   focus="edit", anchor="keypress", kinds=("keypress", *key_text), stamped_kinds=("keypress",), same_task=key_text)
        actual = evaluate("document.getElementById('edit').value")
        require(actual == unicode, "unicode-char", f"expected {unicode!r}, got {actual!r}")
        for field in ("multiline", "editable"):
            for command in ("insertTab", "insertLineBreak"):
                derived_events = ("input",) if command == "insertTab" else key_text
                sample(f"{field}-{command}", [("Input.dispatchKeyEvent", {
                    "type": "rawKeyDown", "key": "Unidentified", "commands": [command]}, True)],
                    focus=field, anchor="keydown", kinds=("keydown", *derived_events), stamped_kinds=("keydown",),
                    same_task=derived_events, editor_command=command)
                sample(f"{field}-{command}-release", [("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Unidentified"}, True)],
                       kinds=("keyup",), stamped_kinds=("keyup",), editor_command=command)
            sample(f"{field}-tail", [("Input.dispatchKeyEvent", {"type": "char", "text": "x"}, True)],
                   anchor="keypress", kinds=("keypress", *key_text), stamped_kinds=("keypress",), same_task=key_text)
            property_name = "value" if field == "multiline" else "innerText"
            actual = evaluate(f"document.getElementById({json.dumps(field)}).{property_name}")
            require(actual == "\t\nx", field, f"expected a literal tab and line break before x, got {actual!r}")

        # Bare CDP is deliberately not guarded. Record the single-line hazard;
        # the signed extension fixture tests that a guarded plan sends neither key.
        sample("single-raw-insertLineBreak", [("Input.dispatchKeyEvent", {
            "type": "rawKeyDown", "key": "Unidentified", "commands": ["insertLineBreak"]}, True)],
            focus="single", anchor="keydown", kinds=())
        sample("single-raw-insertLineBreak-release", [("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Unidentified"}, True)], kinds=())
        actual = evaluate("document.getElementById('single').value")
        emit("Input origin single-line raw editor measurement", {
            "submitCount": evaluate("inputOriginProbe.singleSubmissions()"), "valueChanged": actual != "unchanged",
            "valueContainsLineBreak": "\n" in actual or "\r" in actual})

    emit("Input origin coverage", {"observedKinds": sorted(observed),
                                   "missingKinds": [kind for kind in OBSERVED_KINDS if kind not in observed]})
    emit("Input origin stamp error distribution (ms)", {kind: distribution(values) for kind, values in stamp_errors.items()})
    emit("Input origin mark-converted error distribution (ms)", {kind: distribution(values) for kind, values in converted_errors.items()})
    emit("Input origin live edge error distribution (ms)", {kind: distribution(values) for kind, values in edge_errors.items()})
    emit("Input origin stamp conversion comparison (ms)", {
        "platform": host_platform(),
        "window": STAMP_TOLERANCE_MS,
        "kinds": {kind: {"liveEdge": distribution(edge_errors[kind]),
                         "performanceTimeOrigin": distribution(stamp_errors[kind]),
                         "dateNowMinusPerformanceNow": distribution(converted_errors[kind])}
                  for kind in OBSERVED_KINDS if stamp_errors[kind] or converted_errors[kind] or edge_errors[kind]}})
    comparable = [row for row in derived if row["beforeMessageChannelClear"] is not None]
    differences = [row for row in comparable if row["beforeMessageChannelClear"] != row["beforeAnchorListenerReturn"]]
    emit("Input origin derived event boundaries", {"comparedCount": len(comparable),
                                                   "withoutObservedAnchorCount": len(derived) - len(comparable),
                                                   "allComparableEventsAgree": not differences if comparable else None,
                                                    "differences": differences})
    if failures:
        raise AssertionError("Input origin predicates failed:\n" + "\n".join(failures))
    # Each stamped kind's errors under revision 34's live edge conversion and
    # the two earlier ones, for callers that compare runs (the clock step probe).
    return {"liveEdge": edge_errors, "performanceTimeOrigin": stamp_errors, "dateNowMinusPerformanceNow": converted_errors}


def prepare_tab(call, target, exited, wait_for, url=None):
    """Attach to a tab, load the listener into an isolated world and wait for it.

    With a URL, first navigate the tab there and wait for the new document.
    """
    session = call("Target.attachToTarget", {"targetId": target, "flatten": True})["sessionId"]

    def page(method, params):
        return call(method, params, session_id=session)

    if url is not None:
        navigated = page("Page.navigate", {"url": url})
        if navigated.get("errorText"):
            raise RuntimeError(f"Could not open {url}: {navigated['errorText']}")
        loaded = f"location.href === {json.dumps(url)} && document.readyState === 'complete'"
        wait_for(f"{url} to load", lambda: page("Runtime.evaluate", {"expression": loaded, "returnByValue": True})
                 .get("result", {}).get("value") is True, exited, 10)
    page("Page.bringToFront", {})
    page("Emulation.setFocusEmulationEnabled", {"enabled": True})
    frame_id = page("Page.getFrameTree", {})["frameTree"]["frame"]["id"]
    context = page("Page.createIsolatedWorld", {"frameId": frame_id, "worldName": "cerebellum-input-origin-probe"})["executionContextId"]

    def evaluate(expression):
        result = page("Runtime.evaluate", {"expression": expression, "contextId": context,
                                           "awaitPromise": True, "returnByValue": True})
        if "exceptionDetails" in result:
            raise RuntimeError(f"Input origin listener evaluation failed: {result['exceptionDetails']}")
        return result["result"].get("value")

    wait_for("the input origin fixture body", lambda: evaluate("Boolean(document.body)"), exited, 5)
    evaluate(sentinel_edge_offset())
    evaluate(Path(__file__).with_name("input-origin-listener.js").read_text(encoding="utf-8"))
    ready = "document.visibilityState === 'visible' && document.elementFromPoint(40, 35)?.id === 'pointer'"
    wait_for("the input origin fixture viewport", lambda: evaluate(ready), exited, 10)
    return session, page, evaluate


def wait_for_stamp_age(evaluate, exited, wait_for):
    """Wait until the document is older than the backdated stamps."""
    # A document younger than the stamp can clamp its relative event time
    # at zero even if Chrome passed the requested timestamp to the renderer.
    age_ms = evaluate("performance.now()")
    ready_at = time.monotonic() + max(0, STAMP_AGE_SECONDS + 1 - age_ms / 1000)
    wait_for("a document older than the backdated stamp", lambda: time.monotonic() >= ready_at, exited, STAMP_AGE_SECONDS + 5)


def run(call, exited, wait_for, send_os_input):
    def emit(label, result):
        print(f"{label}: {json.dumps(result, sort_keys=True)}", flush=True)

    # The probe-only Arm job may make Chrome's first launch on a cold runner.
    emit("Input origin browser", call("Browser.getVersion", {}, timeout=180))
    target = call("Target.createTarget", {"url": "about:blank"})["targetId"]
    try:
        session, page, evaluate = prepare_tab(call, target, exited, wait_for)
        wait_for_stamp_age(evaluate, exited, wait_for)
        emit("Input origin setup", {"documentAgeMs": evaluate("performance.now()"),
                                    "backdateSeconds": STAMP_AGE_SECONDS, "captureTailMs": 100,
                                    "beforeMessageChannelClear": "MessageChannel callback has not run; not a task ID",
                                    "beforeAnchorListenerReturn": "capture listener has not returned; not native dispatch identity"})
        def native_control():
            page("Emulation.setFocusEmulationEnabled", {"enabled": False})
            page("Page.bringToFront", {})
            try:
                return send_os_input()
            finally:
                page("Emulation.setFocusEmulationEnabled", {"enabled": True})

        measure(page, evaluate, emit, burst=lambda commands: call.burst(commands, session_id=session),
                send_os_input=native_control, assert_results=True)
    finally:
        call("Target.closeTarget", {"targetId": target})
