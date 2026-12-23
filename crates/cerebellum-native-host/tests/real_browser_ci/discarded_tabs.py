"""Discard an Agent group's tabs in real Chrome and report what Chrome does.

The signed listener sends the plans and checks the replies; this side opens the
person's tabs, discards tabs through Chrome's own API and checks the browser.
Both sides take turns through marker files, as the other sessions do.
"""

from collections import Counter
import contextlib
from http.server import BaseHTTPRequestHandler
import json
import time

from navigation_site import serve


# "form" and "form-expired" show the answer to a form the page has sent. Chrome
# keeps that answer in its cache only for "form".
CASES = ("plain", "redirect", "slow", "form", "form-expired")
KINDS = ("opened", "handed")
# Longer than a read waits for a discarded tab's page before it attaches, so
# this page is still loading when the read's commands arrive.
SLOW_SECONDS = 3

# Prints and compares ids, groups and states only. The one address kept is the
# fixture's own, which finds its tabs.
RECORD_EVENTS = """(() => {
  const events = globalThis.__ckDiscardEvents = [];
  const note = (event, tabId, fields = {}) => events.push({event, tabId, ...fields});
  chrome.tabs.onReplaced.addListener((addedId, removedId) => note("tabs.onReplaced", addedId, {removedId}));
  chrome.tabs.onUpdated.addListener((tabId, change, {groupId, discarded, status}) =>
    note("tabs.onUpdated", tabId, {changed: Object.keys(change).sort(), groupId, discarded, status}));
  chrome.tabs.onRemoved.addListener(tabId => note("tabs.onRemoved", tabId));
  chrome.tabs.onActivated.addListener(({tabId}) => note("tabs.onActivated", tabId));
  chrome.windows.onFocusChanged.addListener(windowId => note("windows.onFocusChanged", null, {windowId}));
  // Chrome is alone on this desktop, so no event shows that it came forward as
  // an application. The calls that could do that are recorded instead.
  for (const [name, api] of [["tabs.update", chrome.tabs], ["windows.update", chrome.windows]]) {
    const update = api.update.bind(api);
    api.update = (...args) => { note(name, null); return update(...args); };
  }
  return true;
})()"""

FRONT = """(async () => ({
  activeTabs: (await chrome.tabs.query({active: true})).map(({id, windowId}) => [windowId, id]).sort(),
  windows: (await chrome.windows.getAll()).map(({id, focused, state}) => [id, focused, state]).sort(),
  lastFocused: (await chrome.windows.getLastFocused()).id,
}))()"""

FRONT_EVENTS = ("tabs.onActivated", "windows.onFocusChanged", "tabs.update", "windows.update")


@contextlib.contextmanager
def discard_site():
    """Pages at /CASE/KIND that behave as their case says from the second load on.

    Yields the site's address and how often each method and path was requested.
    """
    requests = Counter()

    class Site(BaseHTTPRequestHandler):
        def do_GET(self):
            case, _, kind = self.path[1:].partition("/")
            if case not in (*CASES, "landed") or kind not in KINDS:
                self.send_error(404)
                return
            requests["GET", self.path] += 1
            load = requests["GET", self.path]
            if case.startswith("form"):
                self.page("<form method=post></form><script>document.forms[0].submit()</script>", "no-store")
                return
            if case == "redirect" and load > 1:
                self.send_response(302)
                # Another host, so the page also moves to another renderer.
                self.send_header("Location", f"http://localhost:{self.server.server_port}/landed/{kind}")
                self.end_headers()
                return
            if case == "slow" and load > 1:
                time.sleep(SLOW_SECONDS)
            # Uncached, so that a load always asks the server and meets its case.
            self.heading(f"{case} {kind} load {load}", "no-store")

        def do_POST(self):
            self.rfile.read(int(self.headers["Content-Length"]))
            case, _, kind = self.path[1:].partition("/")
            requests["POST", self.path] += 1
            load = requests["POST", self.path]
            self.heading(f"{case} {kind} load {load}", "no-store" if case == "form-expired" else "max-age=600")

        def heading(self, text, cache):
            self.page(f"<title>{text}</title><h1>{text}</h1>", cache)

        def page(self, html, cache):
            body = f"<!doctype html>{html}".encode("ascii")
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Cache-Control", cache)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with serve(Site) as port:
        yield f"http://127.0.0.1:{port}", requests


def follow(events, tab_id):
    """The ids Chrome gave one tab, oldest first, and the events that named any of them."""
    ids = [tab_id]
    named = []
    for event in events:
        if event["event"] == "tabs.onReplaced" and event["removedId"] == ids[-1]:
            ids.append(event["tabId"])
        if event["tabId"] in ids:
            named.append(event)
    return ids, named


def assert_background(before, after, events):
    moved = [event for event in events if event["event"] in FRONT_EVENTS]
    assert after == before and not moved, f"the read changed what is in front: {before} -> {after}; {moved}"


def drive(root, base, requests, exited, *, wait_for, evaluate):
    """Run every case. `evaluate` runs an expression in the extension's worker."""
    evaluate(RECORD_EVENTS)
    for case in CASES:
        drive_case(case, root, base, requests, exited, wait_for, evaluate)


def drive_case(case, root, base, requests, exited, wait_for, evaluate):
    def marker(step):
        return root / f"discard-{case}-{step}"

    def wait(step):
        wait_for(f"signed listener: {case} tabs {step}", marker(step).exists, exited, 30)

    def tabs(ids):
        return evaluate(f"Promise.all({json.dumps(ids)}.map(id => chrome.tabs.get(id))).then(tabs => tabs.map("
                        "({id, groupId, windowId, active, discarded, status}) => "
                        "({id, groupId, windowId, active, discarded, status})))")

    def shown(kind):
        # By title: the form cases first show the page that sends the form.
        return evaluate(f"chrome.tabs.query({{}}).then(tabs => tabs.find(tab => tab.title === "
                        f"{json.dumps(f'{case} {kind} load 1')} && tab.status === 'complete') ?? null)")

    def settled_front():
        # A new window takes the focus a moment after Chrome reports it.
        last = None
        while (front := evaluate(FRONT)) != last:
            last = front
            time.sleep(0.5)
        return front

    def report_reload(tab_id):
        # Only printed: the extension relies on neither answer.
        ids = evaluate(f"""(async () => {{
          const {{id}} = await chrome.tabs.discard({tab_id});
          __ckDiscardEvents.length = 0;
          await chrome.tabs.reload(id);
          await new Promise(resolve => setTimeout(resolve, 500));
          return {{discarded: id, replaced: __ckDiscardEvents.filter(({{event}}) => event === "tabs.onReplaced"),
            afterReload: (await chrome.tabs.get(id).catch(() => null))?.id ?? null}};
        }})()""")
        print(f"chrome.tabs.reload of a discarded tab: {json.dumps(ids)}", flush=True)

    wait("opened")
    wait_for(f"{case} page the agent opened", lambda: shown("opened"), exited, 8)
    opened = shown("opened")
    group = opened["groupId"]
    assert group >= 0, opened
    # A person dragging a tab of theirs into the Agent group, by Chrome's API
    # and not through the extension's records.
    handed = evaluate(f"chrome.tabs.create({{url: {json.dumps(f'{base}/{case}/handed')}, "
                      f"windowId: {opened['windowId']}, active: false}}).then(tab => tab.id)")
    first_ids = [opened["id"], handed]
    wait_for(f"{case} page the person opened", lambda: shown("handed"), exited, 8)
    assert evaluate(f"chrome.tabs.group({{groupId: {group}, tabIds: [{handed}]}})") == group
    # The person works in another window, so a read that raised the tabs' window
    # or showed one of the tabs would change what is in front.
    person = evaluate("chrome.windows.create({url: 'about:blank', focused: true}).then(({id}) => id)")
    marker("handed").touch()

    wait("claimed")
    before = settled_front()
    evaluate("(__ckDiscardEvents.length = 0, true)")
    for tab_id in first_ids:
        evaluate(f"chrome.tabs.discard({tab_id}).then(() => true)")

    def discarded_ids():
        events = evaluate("__ckDiscardEvents")
        ids = [follow(events, tab_id)[0][-1] for tab_id in first_ids]
        return ids if all(tab["discarded"] for tab in tabs(ids)) else None

    wait_for(f"discarded {case} tabs", discarded_ids, exited, 5)
    ids = discarded_ids()
    for tab in tabs(ids):
        assert tab["groupId"] == group and not tab["active"], (group, tab)
    marker("discarded").touch()

    wait("read")
    events = evaluate("__ckDiscardEvents")
    keeps_id = ids == first_ids
    if keeps_id and case.startswith("form"):
        # The extension has to reload such a tab, and Chrome brings the tab
        # forward to ask about the form. PROTOCOL.md names this limit.
        moved = [event for event in events if event["event"] in FRONT_EVENTS]
        print(f"Discarded {case} tabs with kept ids: a read moves what is in front: {json.dumps(moved)}", flush=True)
    else:
        assert_background(before, evaluate(FRONT), events)
    assert evaluate(f"chrome.tabGroups.get({group}).then(({{title}}) => title)") == "Fonso"
    for kind, first_id, discarded_id in zip(KINDS, first_ids, ids):
        chain, named = follow(events, first_id)
        [tab] = tabs([chain[-1]])
        assert tab["groupId"] == group and not tab["discarded"], (group, tab)
        path = f"/{case}/{kind}"
        # One load by the first read: refused input and later reads load nothing,
        # and no form is sent a second time.
        expected = (1, 1) if case.startswith("form") else (2, 0)
        assert (requests["GET", path], requests["POST", path]) == expected, (path, requests)
        if keeps_id:
            print(f"Discarded {case} tab ({kind}): this Chrome keeps the tab id on a discard.", flush=True)
        facts = {"idBefore": first_id, "idDiscarded": discarded_id, "idLoaded": chain[-1], "groupId": group,
                 "tabWindowInFront": before["lastFocused"] == tab["windowId"]}
        print(f"Discarded {case} tab ({kind}): {json.dumps(facts)}; events: {json.dumps(named)}", flush=True)
    if case == "plain":
        report_reload(ids[0])
    # Asked for again: Chrome may have given a tab another id since.
    evaluate(f"Promise.all([chrome.tabs.query({{groupId: {group}}}).then(tabs => chrome.tabs.remove(tabs.map(tab => tab.id))), "
             f"chrome.windows.remove({person})]).then(() => true)")
    marker("verified").touch()
