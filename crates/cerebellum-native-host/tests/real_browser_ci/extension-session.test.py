#!/usr/bin/env python3
"""Exercise the fixture's active-tab readiness without Chrome or wall-clock delays."""

import runpy
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import MagicMock, Mock, patch


fixture = runpy.run_path(str(Path(__file__).with_name("extension-session.py")))
DownloadInputTrace = fixture["DownloadInputTrace"]
poll_popup_paint = fixture["poll_popup_paint"]
URL = "http://127.0.0.1:8080/"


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


if __name__ == "__main__":
    unittest.main()
