"""Measure how a wall-clock step moves Chrome's CDP input stamps under each of
the extension's stamp conversions.

From revision 34 the extension converts the agent's CDP wall-clock stamp to a
document's event timeline as `stamp - (Date.now() - performance.now())`, with
that offset read where Date.now() ticks over to the next millisecond
(`liveEdge`). Revision 33 subtracted `performance.timeOrigin`
(`performanceTimeOrigin`), and revision 32 the floored live offset
(`dateNowMinusPerformanceNow`). Chrome 152 and later convert the stamp to
monotonic ticks in the browser process with its live clocks at dispatch,
while timeOrigin keeps the renderer's reading of the two clocks from when the
document was created. This probe opens tab A on one site and measures it,
stops the runner's time synchronization, steps the wall clock, then opens tab
B on another site so a new renderer starts after the step. It measures both
tabs, then a new document in tab A's renderer, and prints each measurement's
error distributions for all three conversions. It changes no attribution
rule and does not fail on the errors: the numbers are the result, and the
`Clock step live edge check` line compares the live edge errors with their
pass bars.

Run it only on a disposable GitHub-hosted runner; it changes the system clock.
"""

import contextlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import shutil
import subprocess
import sys
import threading
import time

from input_origin_probe import OBSERVED_KINDS, distribution, host_platform, measure, prepare_tab, wait_for_stamp_age


WINDOWS = sys.platform == "win32"
# Steps to try in order. If the runner's clock does not take the first, or
# something undoes it, try a negative step and then a larger one.
STEPS_SECONDS = (0.050, -0.050, 0.500)
# Chrome on Windows extrapolates its wall clock from the monotonic clock and
# resynchronizes it with the system clock about every 60 seconds, so tabs are
# measured again after that.
LATE_MEASUREMENT_SECONDS = 70
# Pass bars for the live edge conversion's largest absolute error. On Linux
# every row must meet it. On Windows the browser and each renderer re-read the
# system clock at different times for up to 60 seconds after a step, so only
# the rows measured after that must meet the looser bar.
LIVE_EDGE_BAR_MS = {"linux": 0.25, "windows": 1.0}
WINDOWS_LATE_ROWS = ("tab-a-late", "tab-b-late", "tab-a-new-document-after-step")
SITE_HOSTS = ("site-a.test", "site-b.test")
CHROME_ARGS = [f"--host-resolver-rules={', '.join(f'MAP {host} 127.0.0.1' for host in SITE_HOSTS)}",
               "--disable-features=HttpsUpgrades"]
LINUX_SYNC_UNITS = ("systemd-timesyncd.service", "chrony.service", "chronyd.service", "ntp.service", "ntpsec.service")
WINDOWS_SYNC_SERVICES = ("W32Time", "vmictimesync")


def wall_minus_monotonic_ms(samples=60):
    """The wall clock's offset from the monotonic clock, in milliseconds.

    Python 3.12 on Windows reads a coarse wall clock that rounds down. The
    largest of samples spread over more than one clock tick is the closest.
    """
    best = None
    for _ in range(samples):
        value = (time.time() - time.monotonic()) * 1000
        best = value if best is None else max(best, value)
        time.sleep(0.001)
    return best


def step_accepted(requested_seconds, observed_ms):
    """Whether the observed offset change is within half of the requested step."""
    requested_ms = requested_seconds * 1000
    return abs(observed_ms - requested_ms) <= abs(requested_ms) / 2


def command(args, timeout=60):
    try:
        done = subprocess.run(args, capture_output=True, text=True, timeout=timeout)
        return {"args": args, "status": done.returncode, "stdout": done.stdout.strip()[-500:], "stderr": done.stderr.strip()[-500:]}
    except (OSError, subprocess.SubprocessError) as error:
        return {"args": args, "status": None, "error": str(error)[:500]}


class LinuxClock:
    """Stops time synchronization and steps CLOCK_REALTIME through sudo."""

    def __init__(self):
        self.stopped = []
        self.ntp = None
        self.log = []

    def stop_sync(self):
        self.ntp = command(["timedatectl", "show", "--property=NTP", "--value"]).get("stdout")
        self.log.append(command(["sudo", "-n", "timedatectl", "set-ntp", "false"]))
        for unit in LINUX_SYNC_UNITS:
            if command(["systemctl", "is-active", "--quiet", unit])["status"] == 0:
                result = command(["sudo", "-n", "systemctl", "stop", unit])
                self.log.append(result)
                if result["status"] == 0:
                    self.stopped.append(unit)
        return {"stoppedUnits": self.stopped, "ntpBefore": self.ntp, "commands": self.log}

    def step(self, seconds):
        # Step relative to the current reading inside one root process, so the
        # time spent starting sudo does not change the size of the step.
        script = ("import sys, time; time.clock_settime(time.CLOCK_REALTIME, "
                  "time.clock_gettime(time.CLOCK_REALTIME) + float(sys.argv[1]))")
        return command(["sudo", "-n", sys.executable, "-c", script, repr(seconds)])

    def restore_sync(self):
        results = [command(["sudo", "-n", "systemctl", "start", unit]) for unit in self.stopped]
        if self.ntp == "yes":
            results.append(command(["sudo", "-n", "timedatectl", "set-ntp", "true"]))
        return results


class WindowsClock:
    """Stops the Windows time services and steps the clock with Set-Date."""

    def __init__(self):
        self.shell = shutil.which("pwsh") or shutil.which("powershell")
        self.stopped = []
        self.log = []

    def powershell(self, script):
        return command([self.shell, "-NoProfile", "-NonInteractive", "-Command", script])

    def stop_sync(self):
        for service in WINDOWS_SYNC_SERVICES:
            state = self.powershell(f"(Get-Service -Name {service} -ErrorAction SilentlyContinue).Status")
            self.log.append(state)
            if state.get("stdout") == "Running":
                result = self.powershell(f"Stop-Service -Name {service} -Force")
                self.log.append(result)
                if result["status"] == 0:
                    self.stopped.append(service)
        return {"stoppedServices": self.stopped, "commands": self.log}

    def step(self, seconds):
        # Set-Date -Adjust adds to the current time within one process.
        ticks = round(seconds * 10_000_000)
        return self.powershell(f"Set-Date -Adjust ([TimeSpan]::FromTicks({ticks})) | Out-Null")

    def restore_sync(self):
        results = [self.powershell(f"Start-Service -Name {service}") for service in self.stopped]
        results.append(self.powershell("w32tm /resync /force"))
        return results


@contextlib.contextmanager
def two_sites():
    """Serve an empty page; Chrome maps both site hosts to this server."""

    class Site(BaseHTTPRequestHandler):
        def do_GET(self):
            body = b"<!doctype html><html><head><title>Clock step probe</title></head><body></body></html>"
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Site)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        port = server.server_address[1]
        yield tuple(f"http://{host}:{port}/" for host in SITE_HOSTS)
    finally:
        server.shutdown()
        server.server_close()


def renderer_processes(call):
    """Chrome's renderer process IDs, or None if Chrome does not report them."""
    try:
        info = call("SystemInfo.getProcessInfo", {}, timeout=10)["processInfo"]
    except (AssertionError, RuntimeError, KeyError):
        return None
    return sorted(process["id"] for process in info if process.get("type") == "renderer")


def renderer_view(evaluate):
    """How the renderer itself sees its two clocks now."""
    return evaluate("""(() => {
      const age = performance.now();
      const live = Date.now() - age;
      const edge = globalThis.inputOriginEdgeOffset?.();
      return { timeOriginMs: performance.timeOrigin, documentAgeMs: age,
               dateNowMinusPerformanceNowMinusTimeOriginMs: live - performance.timeOrigin,
               liveEdgeMinusTimeOriginMs: edge === undefined ? null : edge - performance.timeOrigin };
    })()""")


def pooled(errors):
    """One distribution over every stamped kind, per conversion."""
    return {conversion: distribution([value for kind in OBSERVED_KINDS for value in by_kind[kind]])
            for conversion, by_kind in errors.items()}


def live_edge_check(measurements, windows=WINDOWS):
    """Compare each row's live edge errors with the platform's pass bar.

    A row passes when every stamped event had a clean edge measurement and
    its largest absolute error is within the bar. On Windows, rows measured
    before both Chrome processes re-read the system clock are reported but
    not held to the bar.
    """
    bar = LIVE_EDGE_BAR_MS["windows" if windows else "linux"]
    rows = []
    for row in measurements:
        edge = row["pooled"]["liveEdge"]
        held = not windows or row["label"] in WINDOWS_LATE_ROWS
        passed = (edge["sampleCount"] > 0 and edge["invalidCount"] == 0
                  and edge["maxAbsoluteErrorMs"] <= bar)
        rows.append({"label": row["label"], "heldToBar": held, "passed": passed,
                     "sampleCount": edge["sampleCount"], "invalidCount": edge["invalidCount"],
                     "maxAbsoluteErrorMs": edge.get("maxAbsoluteErrorMs")})
    return {"barMs": bar, "passed": all(row["passed"] for row in rows if row["heldToBar"]), "rows": rows}


def run(call, exited, wait_for, clock=None):
    clock = clock or (WindowsClock() if WINDOWS else LinuxClock())
    summary = {"platform": host_platform(), "measurements": []}

    def emit(label, result):
        print(f"{label}: {json.dumps(result, sort_keys=True)}", flush=True)

    emit("Clock step browser", call("Browser.getVersion", {}, timeout=180))
    step_at = None
    applied = 0.0
    baseline_ms = None

    def tab(target, url, label):
        """Open url in target, measure it and record the result."""
        before = renderer_processes(call)
        session, page, evaluate = prepare_tab(call, target, exited, wait_for, url)
        after = renderer_processes(call)
        wait_for_stamp_age(evaluate, exited, wait_for)
        opened = {"label": label, "url": url, "rendererProcessesBefore": before, "rendererProcessesAfter": after,
                  "newRendererProcesses": None if before is None or after is None else sorted(set(after) - set(before))}
        emit("Clock step tab", opened)
        return {"page": page, "evaluate": evaluate, "session": session}

    def measured(handle, label):
        handle["page"]("Page.bringToFront", {})
        view = renderer_view(handle["evaluate"])
        cases = []

        def quiet(name, result):
            # Keep only what explains a gap in the distributions.
            if name == "Input origin observation":
                cases.append({"case": result["case"], "missingTrustedKinds": result["missingTrustedKinds"]})

        errors = measure(handle["page"], handle["evaluate"], quiet,
                         burst=lambda commands: call.burst(commands, session_id=handle["session"]))
        row = {"label": label,
               "secondsSinceStep": None if step_at is None else round(time.monotonic() - step_at, 1),
               "wallStepSinceBaselineMs": None if baseline_ms is None else round(wall_minus_monotonic_ms() - baseline_ms, 3),
               "rendererView": view,
               "pooled": pooled(errors),
               "kinds": {kind: {conversion: distribution(by_kind[kind]) for conversion, by_kind in errors.items()}
                         for kind in OBSERVED_KINDS if errors["performanceTimeOrigin"][kind]},
               "casesMissingTrustedKinds": [case for case in cases if case["missingTrustedKinds"]]}
        summary["measurements"].append(row)
        emit("Clock step measurement", row)

    with two_sites() as (site_a, site_b):
        tab_a = call("Target.createTarget", {"url": "about:blank"})["targetId"]
        tab_b = None
        try:
            a = tab(tab_a, site_a, "tab-a")
            # Measuring tab A first also makes Chrome convert a stamp before the
            # step. Chrome 151 and earlier fixed the browser's conversion offset
            # at its first use; later versions convert at each dispatch.
            measured(a, "tab-a-before-step")

            summary["sync"] = clock.stop_sync()
            attempts = []
            for seconds in STEPS_SECONDS:
                # Each attempt is measured from just before it, so an earlier
                # attempt that only partly took is not counted again.
                baseline_ms = wall_minus_monotonic_ms()
                result = clock.step(seconds)
                time.sleep(1)
                observed = wall_minus_monotonic_ms() - baseline_ms
                # Undo what the clock actually moved, not what was asked for.
                applied += observed / 1000
                attempts.append({"requestedMs": seconds * 1000, "observedMs": round(observed, 3), "command": result})
                if result["status"] == 0 and step_accepted(seconds, observed):
                    step_at = time.monotonic()
                    break
            summary["stepAttempts"] = attempts
            emit("Clock step applied", {"attempts": attempts, "accepted": step_at is not None})
            if step_at is None:
                raise RuntimeError("the runner's wall clock did not take any of the steps")

            measured(a, "tab-a-after-step")
            tab_b = call("Target.createTarget", {"url": "about:blank"})["targetId"]
            b = tab(tab_b, site_b, "tab-b")
            measured(b, "tab-b-after-step")
            late = step_at + LATE_MEASUREMENT_SECONDS
            wait_for("the late measurement", lambda: time.monotonic() >= late, exited, LATE_MEASUREMENT_SECONDS + 5)
            measured(a, "tab-a-late")
            measured(b, "tab-b-late")
            # A new document in tab A's renderer, created after the step.
            a_next = tab(tab_a, site_a + "next", "tab-a-new-document")
            measured(a_next, "tab-a-new-document-after-step")
        finally:
            restore = {"steppedBackMs": round(-applied * 1000, 3),
                       "command": clock.step(-applied) if abs(applied) >= 0.001 else None,
                       "sync": clock.restore_sync()}
            emit("Clock step restored", restore)
            for target in (tab_a, tab_b):
                if target is not None:
                    with contextlib.suppress(AssertionError, RuntimeError):
                        call("Target.closeTarget", {"targetId": target})
    summary["liveEdgeCheck"] = live_edge_check(summary["measurements"])
    emit("Clock step live edge check", summary["liveEdgeCheck"])
    emit("Clock step summary", summary)
