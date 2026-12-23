#!/usr/bin/env python3
"""Exercise the browser fixture without launching Chrome."""

from concurrent.futures import ThreadPoolExecutor
from http.client import HTTPConnection
import json
from io import BytesIO
import runpy
from threading import Event
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import MagicMock, Mock, patch
from urllib.parse import urlsplit

import discarded_tabs
from navigation_site import navigation_site

fixture = runpy.run_path(str(Path(__file__).with_name("extension-session.py")))
origin_probe = runpy.run_path(str(Path(__file__).with_name("input_origin_probe.py")))
DownloadInputTrace = fixture["DownloadInputTrace"]
poll_popup_paint = fixture["poll_popup_paint"]
URL = "http://127.0.0.1:8080/"


class TabReturnTests(unittest.TestCase):
    def test_only_the_named_tab_can_leave_its_group(self):
        check = fixture["assert_tab_return"]
        before = {
            1: {"url": URL + "return", "groupId": 7},
            2: {"url": URL + "keep", "groupId": 7},
            3: {"url": URL + "outside", "groupId": -1},
        }
        returned = {**before, 1: {"url": URL + "return", "groupId": -1}}
        check(before, returned, 1)
        for case, observed in (
            ("still grouped", before),
            ("closed", {2: returned[2], 3: returned[3]}),
            ("sibling ungrouped", {**returned, 2: {"url": URL + "keep", "groupId": -1}}),
            ("outside tab navigated", {**returned, 3: {"url": URL + "another", "groupId": -1}}),
        ):
            with self.subTest(case=case), self.assertRaises(AssertionError):
                check(before, observed, 1)


class DiscardedTabTests(unittest.TestCase):
    def test_follows_a_tab_through_its_new_ids_and_keeps_only_its_events(self):
        def updated(tab):
            return {"event": "tabs.onUpdated", "tabId": tab}

        def replaced(old, new):
            return {"event": "tabs.onReplaced", "tabId": new, "removedId": old}

        first, other, second = replaced(1, 5), replaced(2, 6), replaced(5, 7)
        events = [updated(9), first, updated(5), other, updated(6), second, updated(7)]
        self.assertEqual(discarded_tabs.follow(events, 1), ([1, 5, 7], [first, updated(5), second, updated(7)]))
        self.assertEqual(discarded_tabs.follow([updated(1), updated(2)], 1), ([1], [updated(1)]))

    def test_a_read_that_changes_what_is_in_front_fails_even_if_it_is_undone(self):
        front = {"activeTabs": [[3, 1]], "windows": [[3, True, "normal"]], "lastFocused": 3}
        check = discarded_tabs.assert_background
        check(front, dict(front), [{"event": "tabs.onUpdated", "tabId": 5}])
        with self.assertRaises(AssertionError):
            check(front, {**front, "activeTabs": [[3, 5]]}, [])
        for event in discarded_tabs.FRONT_EVENTS:
            with self.subTest(event=event), self.assertRaises(AssertionError):
                check(front, dict(front), [{"event": event, "tabId": 5}])


class NavigationReportTests(unittest.TestCase):
    def test_line_break_report_is_not_visible_until_its_payload_is_written(self):
        opened = Event()
        release_writer = Event()
        original_open = Path.open
        payload = "keys=0&submissions=0&unchanged=true"
        with TemporaryDirectory() as scratch:
            root = Path(scratch)
            marker = root / "key-default-line-break"

            def paused_open(path, mode="r", *args, **kwargs):
                handle = original_open(path, mode, *args, **kwargs)
                if path.name == marker.name and mode == "w":
                    opened.set()
                    if not release_writer.wait(5):
                        handle.close()
                        raise TimeoutError("line-break report writer was not released")
                return handle

            def send_report(base):
                address = urlsplit(base)
                connection = HTTPConnection(address.hostname, address.port, timeout=5)
                try:
                    connection.request("GET", f"/key-default-line-break?{payload}")
                    return connection.getresponse().status
                finally:
                    connection.close()

            with navigation_site(root) as (base, _), patch.object(Path, "open", paused_open), ThreadPoolExecutor(1) as client:
                response = client.submit(send_report, base)
                try:
                    self.assertTrue(opened.wait(5), "the report did not reach the server")
                    self.assertFalse(marker.exists(), "the consumer can see the final report before the writer finishes")
                finally:
                    release_writer.set()
                self.assertEqual(response.result(5), 204)
                self.assertEqual(marker.read_text(encoding="ascii"), payload)


class Browser:
    def __init__(self, case, *, draw_at=float("inf"), draw_when_resized=False):
        self.case = case
        self.draw_at = draw_at
        self.draw_when_resized = draw_when_resized
        self.now = 0
        self.calls = []

    def monotonic(self):
        return self.now

    def sleep(self, seconds):
        self.now += seconds

    def call(self, method, params, *, session_id=None, timeout=5):
        self.calls.append((method, params))
        if method == "Target.getTargets":
            return {"targetInfos": [{"type": "page", "url": URL + self.case, "targetId": "fixture"}]}
        if method == "Target.attachToTarget" and params["targetId"] == "fixture":
            return {"sessionId": "page"}
        if method == "Runtime.evaluate" and session_id == "worker":
            return {"result": {"value": {"active": self.case == "active"}}}
        if method == "Runtime.evaluate" and session_id == "page" and params["expression"] in (
            "window.__ckFixtureState()", fixture["POPUP_PAINT_STATE"],
        ):
            paints = [{"name": "first-paint"}] if self.now >= self.draw_at else []
            return {"result": {"value": {"paints": paints, "rafTicks": 1, "visibility": "visible"}}}
        if method == "Browser.getWindowForTarget" and params["targetId"] == "fixture":
            return {"windowId": 2, "bounds": {"width": 600}}
        if method == "Browser.setWindowBounds" and params == {"windowId": 2, "bounds": {"width": 601}}:
            if self.draw_when_resized:
                self.draw_at = self.now + 0.1
            return {}
        if method == "Target.detachFromTarget" and params["sessionId"] == "page":
            return {}
        raise AssertionError((method, params, session_id, timeout))


class ReadinessTests(unittest.TestCase):
    def set_up_trace(self, browser):
        root = MagicMock()
        marker = root.__truediv__.return_value
        trace = DownloadInputTrace(browser.call, root, URL, 0)
        trace.worker = "worker"
        trace.observe_windows = Mock()
        clock = patch.dict(DownloadInputTrace.arm.__globals__, time=browser)
        clock.start()
        self.addCleanup(clock.stop)
        log = patch("builtins.print")
        log.start()
        self.addCleanup(log.stop)
        return trace, marker

    def test_passive_paint_arms_active_without_resizing(self):
        browser = Browser("active", draw_at=0.1)
        trace, marker = self.set_up_trace(browser)
        marker.touch.side_effect = lambda **_: self.assertGreaterEqual(browser.now, browser.draw_at)

        trace.arm("active")

        marker.touch.assert_called_once_with(exist_ok=False)
        self.assertNotIn("Browser.setWindowBounds", [method for method, _ in browser.calls])

    def test_nudges_a_visible_tab_that_has_raf_but_no_first_paint(self):
        browser = Browser("active", draw_when_resized=True)
        trace, marker = self.set_up_trace(browser)
        marker.touch.side_effect = lambda **_: self.assertGreaterEqual(browser.now, browser.draw_at)

        trace.arm("active")

        marker.touch.assert_called_once_with(exist_ok=False)
        self.assertEqual([method for method, _ in browser.calls].count("Browser.setWindowBounds"), 1)
        self.assertGreaterEqual(browser.now, 5)

    def test_missing_first_paint_fails_without_releasing_listener(self):
        browser = Browser("active")
        trace, marker = self.set_up_trace(browser)

        with self.assertRaisesRegex(RuntimeError, "test Chrome never drew the active fixture page"):
            trace.arm("active")

        marker.touch.assert_not_called()
        self.assertEqual(browser.calls[-1], ("Target.detachFromTarget", {"sessionId": "page"}))
        self.assertEqual(browser.now, 10)

    def test_background_is_armed_without_trying_to_make_it_paint(self):
        browser = Browser("background")
        trace, marker = self.set_up_trace(browser)

        trace.arm("background")

        marker.touch.assert_called_once_with(exist_ok=False)
        self.assertEqual([method for method, _ in browser.calls], ["Target.getTargets", "Runtime.evaluate"])

    def test_presented_popup_waits_for_first_paint_and_runs_once(self):
        for case in ("direct", "hop"):
            with self.subTest(case=case), TemporaryDirectory() as directory:
                root = Path(directory)
                browser = Browser(f"popup-page-{case}", draw_when_resized=True)
                painted = root / f"popup-{case}-painted"

                def call(*args, **kwargs):
                    self.assertFalse(painted.exists(), "released before the paint check detached")
                    return browser.call(*args, **kwargs)

                with patch.dict(poll_popup_paint.__globals__, time=browser), patch("builtins.print"):
                    poll_popup_paint(call, root, URL.rstrip("/"))
                    self.assertEqual(browser.calls, [])
                    (root / f"popup-{case}-presented").touch()
                    poll_popup_paint(call, root, URL.rstrip("/"))
                    self.assertTrue(painted.is_file())
                    self.assertGreaterEqual(browser.now, browser.draw_at)
                    self.assertEqual(browser.calls[-1], ("Target.detachFromTarget", {"sessionId": "page"}))
                    poll_popup_paint(call, root, URL.rstrip("/"))

    def test_unpainted_popup_does_not_release_the_listener(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            browser = Browser("popup-page-hop")
            (root / "popup-hop-presented").touch()
            with patch.dict(poll_popup_paint.__globals__, time=browser):
                with self.assertRaisesRegex(RuntimeError, "test Chrome never drew the active fixture page"):
                    poll_popup_paint(browser.call, root, URL.rstrip("/"))
            self.assertFalse((root / "popup-hop-painted").exists())


class InputOriginTests(unittest.TestCase):
    def test_sends_seconds_and_an_unstamped_control_even_when_no_event_is_observed(self):
        reports = {}
        calls = []

        def evaluate(expression):
            calls.append(("evaluate", expression))
            if expression == "inputOriginProbe.collect()":
                return {"rows": [], "anchorRow": None, "anchorWindowOpen": False}
            return True

        def emit(label, result):
            if label == "Input origin observation":
                reports[result["case"]] = result

        with patch.object(origin_probe["time"], "time", return_value=1_700_000_030):
            origin_probe["measure"](lambda method, params: calls.append((method, params)), evaluate, emit,
                                    burst=lambda commands: calls.append(("burst", commands)),
                                    send_os_input=lambda: {"status": "skipped", "reason": "mock focus"})

        wheel = [params for method, params in calls if method == "Input.dispatchMouseEvent" and params["type"] == "mouseWheel"]
        self.assertEqual(len(wheel), 2)
        self.assertAlmostEqual(wheel[0]["timestamp"], 1_700_000_000, delta=0.1)
        self.assertNotIn("timestamp", wheel[1])
        self.assertEqual(reports["unstamped-wheel-control"]["referenceStampMs"], wheel[0]["timestamp"] * 1000)
        self.assertEqual(reports["unstamped-wheel-control"]["missingKinds"], ["wheel"])
        self.assertEqual(reports["os-key-control"]["osInput"], {"status": "skipped", "reason": "mock focus"})

        bursts = [commands for method, commands in calls if method == "burst"]
        self.assertEqual([len(commands) for commands in bursts], [2, 2])
        self.assertNotIn("timestamp", bursts[0][1][1])
        stamps = [command[1]["timestamp"] for command in bursts[1]]
        self.assertAlmostEqual(stamps[1] - stamps[0], 0.05, places=5)
        sent = [command["timestampSeconds"] for report in reports.values() for command in report["commands"]
                if command["timestampSeconds"] is not None]
        self.assertEqual(len(sent), len(set(sent)))

        index = next(i for i, (method, _) in enumerate(calls) if method == "Input.insertText")
        self.assertEqual(calls[index - 1][0], "Input.dispatchKeyEvent")
        self.assertEqual(calls[index - 1][1]["type"], "rawKeyDown")
        self.assertAlmostEqual(calls[index - 1][1]["timestamp"], 1_700_000_000, delta=0.1)
        self.assertNotIn("timestamp", calls[index][1])
        _, prepare = calls[index - 2]
        config = json.loads(prepare.removeprefix("inputOriginProbe.prepare(").removesuffix(")"))
        self.assertEqual(config["anchorKind"], "keydown")
        self.assertEqual(reports["insert-text-without-key"]["anchorKind"], "beforeinput")
        self.assertIsNone(reports["insert-text-without-key"]["referenceStampMs"])

    def test_pipe_writes_a_burst_once_and_orders_replies_by_command(self):
        output = BytesIO()
        responses = BytesIO(b'{"id":2,"result":{"second":true}}\x00{"id":1,"result":{"first":true}}\x00'
                            b'{"id":3,"result":{"single":true}}\x00')
        command = Mock(wraps=output)
        cdp = fixture["cdp_pipe"](command, responses)
        burst = [("Input.dispatchMouseEvent", {"type": "mouseWheel", "deltaY": delta}) for delta in (17, 29)]
        self.assertEqual(cdp.burst(burst, session_id="probe"), [{"first": True}, {"second": True}])
        command.write.assert_called_once()
        requests = [json.loads(frame) for frame in output.getvalue().split(b"\x00") if frame]
        self.assertEqual([request["id"] for request in requests], [1, 2])
        self.assertEqual([request["params"]["deltaY"] for request in requests], [17, 29])
        self.assertTrue(all(request["sessionId"] == "probe" for request in requests))
        self.assertEqual(cdp("Page.bringToFront", {}, session_id="probe"), {"single": True})

    def test_coalescing_report_keeps_both_timestamp_candidates(self):
        rows = []
        reports = {}

        def evaluate(expression):
            if expression == "inputOriginProbe.collect()":
                capture = {"rows": list(rows), "anchorRow": None, "anchorWindowOpen": False}
                rows.clear()
                return capture
            return True

        def burst(commands):
            stamped = [params["timestamp"] for _, params in commands if "timestamp" in params]
            rows.append({"kind": "wheel", "trusted": True, "eventEpochMs": stamped[-1] * 1000,
                         "wheel": {"deltaMode": 0, "deltaY": sum(params["deltaY"] for _, params in commands)}})

        def emit(label, result):
            if label == "Input origin observation":
                reports[result["case"]] = result

        origin_probe["measure"](lambda *_: None, evaluate, emit, burst=burst)
        report = reports["burst-two-distinct-stamped-wheels"]
        self.assertTrue(report["coalescing"]["oneWheelWithCombinedPixelDelta"])
        self.assertEqual([candidate["withinOneMs"] for candidate in report["rows"][0]["stampCandidates"]], [False, True])

    def test_compares_three_stamp_conversions_and_applies_the_window_to_the_live_edge_one(self):
        rows = [[{"kind": "pointerdown", "trusted": True, "timestampMs": 5.0, "edgeConvertedErrorMs": 0.1,
                  "eventEpochMinusStampMs": -50.1, "markConvertedErrorMs": -2.6}]]
        comparisons = []

        def evaluate(expression):
            if expression == "inputOriginProbe.collect()":
                return {"rows": rows.pop() if rows else [], "anchorRow": None, "anchorWindowOpen": False}
            if expression.startswith("document.getElementById"):
                return ""
            return 0 if expression == "inputOriginProbe.singleSubmissions()" else True

        def emit(label, result):
            if label == "Input origin stamp conversion comparison (ms)":
                comparisons.append(result)

        failed = None
        try:
            origin_probe["measure"](lambda *_: None, evaluate, emit, burst=lambda _: None, assert_results=True)
        except AssertionError as error:
            failed = str(error)
        # Other cases fail for missing events; the errors of revision 33's and
        # 32's conversions alone must not.
        self.assertIsNotNone(failed)
        self.assertNotIn("mouse-press-1: pointerdown stamp error", failed)
        [comparison] = comparisons
        self.assertEqual(comparison["window"], 2)
        self.assertIn("system", comparison["platform"])
        pointer = comparison["kinds"]["pointerdown"]
        self.assertEqual(pointer["liveEdge"]["outsideWindowCount"], 0)
        self.assertEqual(pointer["performanceTimeOrigin"]["outsideWindowCount"], 1)
        self.assertEqual(pointer["dateNowMinusPerformanceNow"]["outsideWindowCount"], 1)
        self.assertNotIn("wheel", comparison["kinds"])


class ClockStepTests(unittest.TestCase):
    def test_measures_each_tab_around_an_accepted_step_and_steps_back_what_moved(self):
        import clock_step_probe

        offset = {"ms": 0.0}
        printed = []

        class Clock:
            def __init__(self):
                self.steps = []
                self.restored = False

            def stop_sync(self):
                return {"stoppedUnits": ["chrony.service"]}

            def step(self, seconds):
                self.steps.append(seconds)
                # The first step does not take, as if a time service undid it.
                if len(self.steps) > 1:
                    offset["ms"] += seconds * 1000
                return {"status": 0}

            def restore_sync(self):
                self.restored = True
                return []

        class Browser:
            def __init__(self):
                self.targets = 0
                self.renderers = [10]
                self.navigated = []

            def __call__(self, method, params, *, timeout=5, session_id=None):
                if method == "Target.createTarget":
                    self.targets += 1
                    return {"targetId": f"tab-{self.targets}"}
                if method == "Target.attachToTarget":
                    return {"sessionId": f"session-{params['targetId']}"}
                if method == "Page.navigate":
                    self.navigated.append(params["url"])
                    self.renderers.append(10 + len(self.navigated))
                    return {"frameId": "main"}
                if method == "Page.getFrameTree":
                    return {"frameTree": {"frame": {"id": "main"}}}
                if method == "Page.createIsolatedWorld":
                    return {"executionContextId": 1}
                if method == "SystemInfo.getProcessInfo":
                    return {"processInfo": [{"type": "renderer", "id": pid} for pid in self.renderers]}
                if method == "Runtime.evaluate":
                    expression = params["expression"]
                    if "contextId" not in params:
                        return {"result": {"value": True}}
                    if expression == "inputOriginProbe.collect()":
                        value = {"rows": [], "anchorRow": None, "anchorWindowOpen": False}
                    elif expression == "performance.now()":
                        value = 40_000
                    elif "timeOriginMs" in expression:
                        value = {"timeOriginMs": 1.0}
                    else:
                        value = True
                    return {"result": {"value": value}}
                return {}

            def burst(self, commands, *, session_id, timeout=5):
                return [{} for _ in commands]

        clock = Clock()
        browser = Browser()
        with patch.object(clock_step_probe, "wall_minus_monotonic_ms", lambda: offset["ms"]), \
                patch.object(clock_step_probe.time, "sleep"), \
                patch("builtins.print", lambda line, **_: printed.append(line)):
            clock_step_probe.run(browser, lambda: False, lambda description, ready, exited, timeout: None, clock)

        self.assertEqual(clock.steps[:2], [0.05, -0.05])
        self.assertAlmostEqual(clock.steps[-1], 0.05)
        self.assertTrue(clock.restored)
        summary = json.loads(next(line for line in printed if line.startswith("Clock step summary: ")).split(": ", 1)[1])
        self.assertEqual([attempt["observedMs"] for attempt in summary["stepAttempts"]], [0, -50])
        self.assertEqual([row["label"] for row in summary["measurements"]], [
            "tab-a-before-step", "tab-a-after-step", "tab-b-after-step", "tab-a-late", "tab-b-late",
            "tab-a-new-document-after-step"])
        self.assertEqual([row["wallStepSinceBaselineMs"] for row in summary["measurements"]][:2], [None, -50])
        site_a, site_b, next_a = browser.navigated
        self.assertTrue(site_a.startswith("http://site-a.test:") and site_b.startswith("http://site-b.test:"))
        self.assertEqual(next_a, site_a + "next")
        tabs = [json.loads(line.split(": ", 1)[1]) for line in printed if line.startswith("Clock step tab: ")]
        self.assertEqual([tab["newRendererProcesses"] for tab in tabs], [[11], [12], [13]])

    def test_a_step_counts_only_within_half_of_its_size(self):
        import clock_step_probe

        self.assertTrue(clock_step_probe.step_accepted(0.05, 26))
        self.assertFalse(clock_step_probe.step_accepted(0.05, 24))
        self.assertFalse(clock_step_probe.step_accepted(-0.05, 50))
        self.assertTrue(clock_step_probe.step_accepted(-0.05, -74))

    def test_live_edge_bars_hold_every_linux_row_and_only_late_windows_rows(self):
        import clock_step_probe

        def row(label, errors):
            return {"label": label, "pooled": {"liveEdge": origin_probe["distribution"](errors)}}

        rows = [row("tab-a-before-step", [0.1, -0.2]), row("tab-a-after-step", [0.6]),
                row("tab-a-late", [0.9, -0.3]), row("tab-b-late", [0.2, None])]
        linux = clock_step_probe.live_edge_check(rows, windows=False)
        self.assertEqual(linux["barMs"], 0.25)
        self.assertEqual([(entry["heldToBar"], entry["passed"]) for entry in linux["rows"]],
                         [(True, True), (True, False), (True, False), (True, False)])
        self.assertFalse(linux["passed"])
        windows = clock_step_probe.live_edge_check(rows, windows=True)
        self.assertEqual(windows["barMs"], 1.0)
        # A row without a clean edge for every stamped event fails its bar.
        self.assertEqual([(entry["heldToBar"], entry["passed"]) for entry in windows["rows"]],
                         [(False, True), (False, True), (True, True), (True, False)])
        self.assertFalse(windows["passed"])
        self.assertTrue(clock_step_probe.live_edge_check(rows[:3], windows=True)["passed"])

    def test_the_probe_installs_the_sentinel_edge_measurement_whole(self):
        expression = origin_probe["sentinel_edge_offset"]()
        self.assertTrue(expression.startswith("globalThis.inputOriginEdgeOffset = (() => {\n  const edgeOffset = () => {"))
        self.assertTrue(expression.endswith("\n  };\n  return edgeOffset;\n})();"))
        self.assertIn("next === wall + 1", expression)
        self.assertEqual(expression.count("{"), expression.count("}"))


if __name__ == "__main__":
    unittest.main()
