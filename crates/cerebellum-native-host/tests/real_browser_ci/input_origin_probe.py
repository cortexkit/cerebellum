"""Measure CDP input timestamps and capture-listener ordering on a disposable tab."""

import json
import math
from pathlib import Path
import shutil
import statistics
import subprocess
import sys
import time


STAMP_AGE_SECONDS = 30
OBSERVED_KINDS = ("pointerdown", "mousedown", "pointerup", "mouseup", "click", "dblclick",
                  "wheel", "keydown", "keypress", "keyup", "beforeinput", "input")
DERIVED_KINDS = {"keypress", "beforeinput", "input", "click"}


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
            "maxAbsoluteErrorMs": absolute[-1], "withinOneMsCount": sum(value <= 1 for value in absolute)}


def measure(page, evaluate, emit, *, burst, send_os_input=None):
    observed = set()
    stamps_used = set()
    stamp_errors = {kind: [] for kind in OBSERVED_KINDS}
    derived = []

    def sample(name, commands, *, kinds, focus=None, anchor=None, control_for=None, coalescing=False, os_control=False):
        base_stamp = time.time() - STAMP_AGE_SECONDS
        stamp_count = sum(stamped for _, _, stamped in commands)
        # A burst's stamps are 50 ms apart so they remain distinguishable
        # even if Chrome rounds event timestamps. Shift the whole group if
        # the host clock repeats a time already used by another command.
        offsets = [i * 0.050 for i in reversed(range(stamp_count))]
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
                all(row["closeToNow"] and not row["withinOneMsOfStamp"] for row in trusted) if trusted else None)
        for i, row in enumerate(trusted):
            if len(dispatch) == len(stamps) == 1 or (name == "insert-text-after-stamped-raw-key-down" and row["kind"] == "keydown"):
                stamp_errors[row["kind"]].append(row["eventEpochMinusStampMs"])
            if anchor and row["kind"] in DERIVED_KINDS and not row["startsAnchorWindow"]:
                derived.append({"case": name, "kind": row["kind"], "trustedRowIndex": i,
                                "beforeMessageChannelClear": row["beforeMessageChannelClear"],
                                "beforeAnchorListenerReturn": row["beforeAnchorListenerReturn"]})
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
        emit("Input origin observation", result)
        return next((params["timestamp"] for _, params in dispatch if "timestamp" in params), None)

    def mouse(kind, **fields):
        return ("Input.dispatchMouseEvent", {"type": kind, "x": 40, "y": 35, **fields}, True)

    def key(kind, code, key_value, virtual_key, **fields):
        return ("Input.dispatchKeyEvent", {"type": kind, "code": code, "key": key_value,
                                           "windowsVirtualKeyCode": virtual_key, **fields}, True)

    for count in (1, 2):
        sample(f"mouse-press-{count}", [mouse("mousePressed", button="left", clickCount=count)],
               kinds=("pointerdown", "mousedown"))
        sample(f"mouse-release-{count}", [mouse("mouseReleased", button="left", clickCount=count)],
               kinds=("pointerup", "mouseup", "click", "dblclick") if count == 2 else ("pointerup", "mouseup", "click"))
    wheel = mouse("mouseWheel", deltaX=0, deltaY=20)
    wheel_stamp = sample("stamped-wheel", [wheel], kinds=("wheel",))
    sample("unstamped-wheel-control", [(wheel[0], wheel[1], False)], kinds=("wheel",), control_for=wheel_stamp)
    first_wheel = mouse("mouseWheel", deltaX=0, deltaY=17)
    next_wheel = mouse("mouseWheel", deltaX=0, deltaY=29)
    sample("burst-stamped-then-unstamped-wheel", [first_wheel, (next_wheel[0], next_wheel[1], False)],
           kinds=("wheel",), coalescing=True)
    sample("burst-two-distinct-stamped-wheels", [first_wheel, next_wheel], kinds=("wheel",), coalescing=True)

    key_stamp = sample("key-down-with-text", [key("keyDown", "KeyA", "a", 65, text="a", unmodifiedText="a")],
                       focus="edit", anchor="keydown", kinds=("keydown", "keypress", "beforeinput", "input"))
    sample("key-up-after-text", [key("keyUp", "KeyA", "a", 65)], anchor="keyup", kinds=("keyup",))
    if send_os_input:
        sample("os-key-control", [], focus="edit", kinds=("keydown", "keyup"), control_for=key_stamp, os_control=True)

    insert = ("Input.insertText", {"text": "b"}, False)
    # Do not insert a Runtime.evaluate round trip between these two input
    # commands. The MessageChannel callback can still clear the keydown flag
    # before the renderer receives insertText.
    sample("insert-text-after-stamped-raw-key-down", [key("rawKeyDown", "KeyB", "b", 66), insert],
           focus="edit", anchor="keydown", kinds=("keydown", "beforeinput", "input"))
    sample("raw-key-up", [key("keyUp", "KeyB", "b", 66)], anchor="keyup", kinds=("keyup",))
    sample("insert-text-without-key", [insert], focus="edit", anchor="beforeinput", kinds=("beforeinput", "input"))

    for focus, label, code, key_value, virtual_key, text in (
        ("activate", "enter-button", "Enter", "Enter", 13, "\r"),
        ("activate", "space-button", "Space", " ", 32, " "),
        ("toggle", "space-checkbox", "Space", " ", 32, " "),
        ("implicit", "enter-implicit-submit", "Enter", "Enter", 13, "\r"),
    ):
        sample(f"{label}-down", [key("keyDown", code, key_value, virtual_key, text=text, unmodifiedText=text)],
               focus=focus, anchor="keydown", kinds=("keydown", "click") if code == "Enter" else ("keydown",))
        wanted = ("keyup", "click", "input") if focus == "toggle" else ("keyup", "click") if code == "Space" else ("keyup",)
        sample(f"{label}-up", [key("keyUp", code, key_value, virtual_key)], anchor="keyup", kinds=wanted)

    emit("Input origin coverage", {"observedKinds": sorted(observed),
                                   "missingKinds": [kind for kind in OBSERVED_KINDS if kind not in observed]})
    emit("Input origin stamp error distribution (ms)", {kind: distribution(values) for kind, values in stamp_errors.items()})
    comparable = [row for row in derived if row["beforeMessageChannelClear"] is not None]
    differences = [row for row in comparable if row["beforeMessageChannelClear"] != row["beforeAnchorListenerReturn"]]
    emit("Input origin derived event boundaries", {"comparedCount": len(comparable),
                                                   "withoutObservedAnchorCount": len(derived) - len(comparable),
                                                   "allComparableEventsAgree": not differences if comparable else None,
                                                   "differences": differences})


def run(call, exited, wait_for, send_os_input):
    def emit(label, result):
        print(f"{label}: {json.dumps(result, sort_keys=True)}", flush=True)

    # The probe-only Arm job may make Chrome's first launch on a cold runner.
    emit("Input origin browser", call("Browser.getVersion", {}, timeout=180))
    target = call("Target.createTarget", {"url": "about:blank"})["targetId"]
    try:
        session = call("Target.attachToTarget", {"targetId": target, "flatten": True})["sessionId"]

        def page(method, params):
            return call(method, params, session_id=session)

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
        evaluate(Path(__file__).with_name("input-origin-listener.js").read_text(encoding="utf-8"))
        ready = "document.visibilityState === 'visible' && document.elementFromPoint(40, 35)?.id === 'pointer'"
        wait_for("the input origin fixture viewport", lambda: evaluate(ready), exited, 10)

        # A document younger than the stamp can clamp its relative event time
        # at zero even if Chrome passed the requested timestamp to the renderer.
        age_ms = evaluate("performance.now()")
        ready_at = time.monotonic() + max(0, STAMP_AGE_SECONDS + 1 - age_ms / 1000)
        wait_for("a document older than the backdated stamp", lambda: time.monotonic() >= ready_at, exited, STAMP_AGE_SECONDS + 5)
        emit("Input origin setup", {"documentAgeMs": evaluate("performance.now()"),
                                    "backdateSeconds": STAMP_AGE_SECONDS, "captureTailMs": 100,
                                    "beforeMessageChannelClear": "MessageChannel callback has not run; not a task ID",
                                    "beforeAnchorListenerReturn": "capture listener has not returned; not native dispatch identity"})
        measure(page, evaluate, emit, burst=lambda commands: call.burst(commands, session_id=session), send_os_input=send_os_input)
    finally:
        call("Target.closeTarget", {"targetId": target})
