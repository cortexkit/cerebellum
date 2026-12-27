"""Measure stamped input before and during a three-minute Windows clock slew."""

import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
import sys
import time

from clock_step_probe import WindowsClock
from input_origin_probe import SENTINEL, STAMP_AGE_SECONDS, prepare_tab, wait_for_stamp_age


SLEW_PPM = 500
BASELINE_SECONDS = 60
SLEW_SECONDS = 180


class Luid(ctypes.Structure):
    _fields_ = [("low", wintypes.DWORD), ("high", wintypes.LONG)]


class TokenPrivileges(ctypes.Structure):
    _fields_ = [("count", wintypes.DWORD), ("luid", Luid), ("attributes", wintypes.DWORD)]


def api(library, name, result, *parameters):
    function = getattr(library, name)
    function.restype = result
    function.argtypes = parameters
    return function


def check(ok):
    if not ok:
        raise ctypes.WinError(ctypes.get_last_error())  # pyright: ignore[reportAttributeAccessIssue]


class SlewClock:
    def __init__(self):
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)  # pyright: ignore[reportAttributeAccessIssue]
        security = ctypes.WinDLL("advapi32", use_last_error=True)  # pyright: ignore[reportAttributeAccessIssue]
        boolean, handle, dword = wintypes.BOOL, wintypes.HANDLE, wintypes.DWORD
        ptr = ctypes.POINTER
        current_process = api(kernel, "GetCurrentProcess", handle)
        close = api(kernel, "CloseHandle", boolean, handle)
        open_token = api(security, "OpenProcessToken", boolean, handle, dword, ptr(handle))
        lookup = api(security, "LookupPrivilegeValueW", boolean, wintypes.LPCWSTR, wintypes.LPCWSTR, ptr(Luid))
        adjust_token = api(security, "AdjustTokenPrivileges", boolean, handle, boolean, ptr(TokenPrivileges),
                           dword, ptr(TokenPrivileges), ptr(dword))
        token = handle()
        check(open_token(current_process(), 0x20, ctypes.byref(token)))  # TOKEN_ADJUST_PRIVILEGES
        try:
            privilege = TokenPrivileges(count=1, attributes=2)  # SE_PRIVILEGE_ENABLED
            check(lookup(None, "SeSystemtimePrivilege", ctypes.byref(privilege.luid)))
            check(adjust_token(token, False, ctypes.byref(privilege), 0, None, None))
            # Success can still mean the token lacked the privilege.
            check(ctypes.get_last_error() == 0)  # pyright: ignore[reportAttributeAccessIssue]
        finally:
            check(close(token))
        # The precise calls are exported by the system information API set,
        # not kernel32. Older Windows images can use the original calls.
        try:
            precise = ctypes.WinDLL("api-ms-win-core-sysinfo-l1-2-4.dll", use_last_error=True)  # pyright: ignore[reportAttributeAccessIssue]
            kind = ctypes.c_uint64
            self.get_adjustment = api(precise, "GetSystemTimeAdjustmentPrecise", boolean, ptr(kind), ptr(kind), ptr(boolean))
            self.set_adjustment = api(precise, "SetSystemTimeAdjustmentPrecise", boolean, kind, boolean)
            self.api_name = "SetSystemTimeAdjustmentPrecise"
        except (OSError, AttributeError):
            kind = dword  # Units are 100 ns per clock update.
            self.get_adjustment = api(kernel, "GetSystemTimeAdjustment", boolean, ptr(kind), ptr(kind), ptr(boolean))
            self.set_adjustment = api(kernel, "SetSystemTimeAdjustment", boolean, kind, boolean)
            self.api_name = "SetSystemTimeAdjustment"
        self.adjustment_type = kind
        self.read_wall = api(kernel, "GetSystemTimePreciseAsFileTime", None, ptr(wintypes.FILETIME))

    def read(self):
        rate, increment, disabled = self.adjustment_type(), self.adjustment_type(), wintypes.BOOL()
        check(self.get_adjustment(ctypes.byref(rate), ctypes.byref(increment), ctypes.byref(disabled)))
        return rate.value, increment.value, bool(disabled.value)

    def set(self, rate, disabled):
        check(self.set_adjustment(rate, disabled))

    def wall_offset_ns(self):
        wall = wintypes.FILETIME()
        before = time.perf_counter_ns()
        self.read_wall(ctypes.byref(wall))
        after = time.perf_counter_ns()
        return ((wall.dwHighDateTime << 32) + wall.dwLowDateTime) * 100 - (before + after) // 2


def emit(label, result):
    print(f"Clock slew {label}: {json.dumps(result, sort_keys=True)}", flush=True)


def install_sentinel(evaluate):
    fixture = Path(__file__).with_name("clock-slew-listener.js").read_text(encoding="utf-8")
    sentinel = SENTINEL.read_text(encoding="utf-8")
    # Record hits in the baseline fixture even though the shipped observer only
    # diagnoses misses. The mark and matching rules are unchanged.
    hook = "    const outcome = match(event);"
    assert sentinel.count(hook) == 1, "sentinel diagnostic hook changed"
    sentinel = sentinel.replace(hook, hook + """
    if (diagnostics && outcome.agent && activeMark.stamp !== undefined) {
      outcome.offsetTenthsMs = Math.round((event.timeStamp - activeMark.stamp) * 10);
    }
""")
    evaluate(f"(() => {{\n{fixture}\n{sentinel}\n}})()")


def input_sample(number, phase, page, evaluate, exited, wait_for):
    mark = json.dumps(f"{phase}:{number}")
    # Finding a clean tick of the renderer's wall clock can take another try.
    for _ in range(3):
        stamp = time.time() - STAMP_AGE_SECONDS
        reply = evaluate(f"clockSlewProbe.mark({mark}, {stamp!r})")
        if reply["stampAccepted"]:
            break
    else:
        return {"result": "mark_refused"}
    page("Input.dispatchMouseEvent", {"type": "mouseWheel", "x": 40, "y": 35,
                                      "deltaX": 0, "deltaY": 1, "timestamp": stamp})
    rows = []

    def collect():
        nonlocal rows
        rows = evaluate(f"clockSlewProbe.collect({mark}, {reply['sequence']})")
        return rows

    wait_for("the probe wheel event to arrive", collect, exited, 2)
    assert len(rows) == 1 and rows[0]["kind"] == "wheel", rows
    row = rows[0]
    return {"result": "credited" if "agent" in row else "interaction_epoch_changed",
            "offsetTenthsMs": row["offsetTenthsMs"], **({"miss": row["miss"]} if "miss" in row else {})}


def measure(phase, seconds, clock, page, evaluate, exited, wait_for):
    rows = []
    start = time.monotonic()
    offset = clock.wall_offset_ns()
    for number in range(seconds):
        time.sleep(max(0, start + number - time.monotonic()))
        row = input_sample(number, phase, page, evaluate, exited, wait_for)
        rows.append(row)
        emit("sample", {"phase": phase, "second": number, **row})
    time.sleep(max(0, start + seconds - time.monotonic()))
    errors = [abs(row["offsetTenthsMs"]) for row in rows if "offsetTenthsMs" in row]
    assert errors, f"no stamped events measured during {phase}"
    summary = {"phase": phase, "attempts": len(rows), "maxAbsoluteOffsetMs": max(errors) / 10,
               "refused": sum(row["result"] != "credited" for row in rows),
               "markRefusals": sum(row["result"] == "mark_refused" for row in rows),
               "observedWallRatePpm": (clock.wall_offset_ns() - offset) / (time.monotonic() - start) / 1000}
    emit("summary", summary)


def run(call, exited, wait_for):
    if (sys.platform != "win32" or os.environ.get("GITHUB_ACTIONS") != "true"
            or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted"):
        raise RuntimeError("slew the clock only on a disposable GitHub-hosted Windows runner")

    emit("browser", call("Browser.getVersion", {}, timeout=180))
    target = call("Target.createTarget", {"url": "about:blank"})["targetId"]
    try:
        _, page, evaluate = prepare_tab(call, target, exited, wait_for)
        wait_for_stamp_age(evaluate, exited, wait_for)
        install_sentinel(evaluate)
        clock = SlewClock()
        sync = WindowsClock()
        saved_rate, increment, disabled = clock.read()
        try:
            state = sync.stop_sync()
            emit("sync stopped", state)
            assert all(row["status"] == 0 for row in state["commands"]), state
            measure("baseline", BASELINE_SECONDS, clock, page, evaluate, exited, wait_for)
            rate = increment + round(increment * SLEW_PPM / 1_000_000)
            clock.set(rate, False)
            emit("applied", {"api": clock.api_name, "requestedPpm": SLEW_PPM, "adjustment": clock.read()})
            measure("slewing", SLEW_SECONDS, clock, page, evaluate, exited, wait_for)
        finally:
            try:
                clock.set(saved_rate, disabled)
                emit("restored adjustment", {"adjustment": clock.read()})
            finally:
                restored = sync.restore_sync()
                emit("sync restored", restored)
                # The last command asks for an immediate resync, which need
                # not succeed if the Windows Time service was already stopped.
                assert all(row["status"] == 0 for row in restored[:-1]), restored
    finally:
        call("Target.closeTarget", {"targetId": target})
