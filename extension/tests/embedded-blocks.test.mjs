import assert from "node:assert/strict";
import { test } from "node:test";
import { BrowserEvents } from "../events.mjs";
import { NativeBridge } from "../native.mjs";
import { EXTENSION_REVISION } from "../revision.mjs";
import { PopupNavigationRules } from "../popup-navigation-rules.mjs";
import { guardPolicy, route, setup } from "./harness.mjs";

const DENIED = "https://accounts.google.com";
const ROOT = { tabId: 2 };
// Chrome's id for the tab's embedded frame, which the debugger calls "embedded".
const EMBEDDED = 17;

// The extension behind its native port, so each reply is the one the service
// gets, after the debugger has let go of the tab.
async function extension(t, contract = EXTENSION_REVISION) {
  const f = await setup();
  f.agent.popupNavigationRules = new PopupNavigationRules(f.chrome, 0);
  new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent).listen();
  f.chrome.tabData.get(2).status = "complete";
  f.chrome.embed(2, EMBEDDED, "https://example.com/embedded");
  const bridge = new NativeBridge(f.chrome, f.agent);
  bridge.connect();
  const port = f.chrome.ports.at(-1);
  t.after(async () => { bridge.drop(); await bridge.disconnecting; });
  const relay = (id, body) => port.onMessage.emit({ type: "relay", message: { id, epoch: 60, body } });
  port.onMessage.emit({ type: "host_accepted", protocol: 1, epoch: 60 });
  relay(0, { type: "contract", revision: contract });
  let id = 0;
  const ask = async plan => {
    const mine = ++id;
    const reply = new Promise(resolve => port.onPost.addListener(({ message }) => {
      if (message.id !== mine) return;
      if (message.body.type === "attached") setImmediate(() => relay(mine, { type: "dispatch" }));
      if (["completed", "refused"].includes(message.body.type)) resolve(message.body);
    }));
    relay(mine, { type: "attach", route, command: plan });
    const body = await reply;
    return body.type === "completed" ? { ...body.result, input: body.input_dispatched } : { refused: JSON.parse(body.reason), input: body.input_dispatched };
  };
  await ask({ version: 2, action: "claim_tab", tab: f.record.handle });
  // Runs `act` in the page while Chrome handles the plan's own command.
  const during = (command, act) => {
    const send = f.chrome.debugger.sendCommand;
    f.chrome.debugger.sendCommand = async (target, method, params) => {
      if (method === command) await act();
      return send(target, method, params);
    };
  };
  const read = () => ask({ version: 2, action: "cdp", tab: f.record.handle, commands: [{ method: "Accessibility.getFullAXTree", params: {} }] });
  const focus = async (policy = guardPolicy(), seen = undefined) => {
    const { interaction_epoch, observer_continuity } = seen ?? await read();
    return ask({ version: 2, action: "cdp", tab: f.record.handle, interaction_epoch, observer_continuity, navigation_guard: policy,
      commands: [{ method: "DOM.focus", params: { backendNodeId: 7 } }] });
  };
  let request = 0;
  const paused = new Map();
  // Chrome's paused request for a document, in the main frame "root" or another.
  // If the guard fails it, Chrome reports that like any other stopped request.
  const pause = (url, { method = "GET", frameId = "embedded", target = ROOT, frame = frameId === "root" && !target.sessionId ? 0 : EMBEDDED, redirected } = {}) => {
    const requestId = `request-${++request}`;
    paused.set(requestId, () => f.chrome.stopLoad(target.tabId, frame, url, { method, redirected }));
    f.chrome.debugger.onEvent.emit(target, "Fetch.requestPaused", { requestId, frameId, request: { url, method }, resourceType: "Document" });
  };
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    const result = await send(target, method, params);
    if (method === "Fetch.failRequest") paused.get(params.requestId)();
    return result;
  };
  // A session rule stops a request that Fetch never sees.
  const failed = (url, { tabId = 2, frameId = EMBEDDED, ...options } = {}) => f.chrome.stopLoad(tabId, frameId, url, options);
  return { ...f, ask, during, read, focus, pause, failed };
}

const answered = f => f.chrome.calls.filter(call => call[0] === "cdp" && ["Fetch.continueRequest", "Fetch.failRequest"].includes(call[2])).map(call => call[2]);

test("a stopped embedded page is named and the call finishes", async t => {
  for (const method of ["GET", "HEAD"]) {
    const f = await extension(t);
    f.during("DOM.focus", () => f.pause(`${DENIED}/signin?token=secret`, { method }));
    const reply = await f.focus();
    assert.equal(reply.refused, undefined);
    assert.equal(reply.results.length, 1);
    assert.equal(reply.input, true);
    assert.deepEqual(reply.embedded_blocked, [DENIED]);
    assert.equal("embedded_blocked_more" in reply, false);
    assert.ok(!JSON.stringify(reply).includes("secret"));
    assert.deepEqual(answered(f), ["Fetch.failRequest"], "the request itself stays blocked");
  }
});

test("a navigation whose page embeds an unapproved site finishes too", async t => {
  const f = await extension(t);
  const { tab } = await f.ask({ version: 2, action: "open_tab" });
  const tabId = [...f.tabs.tabs].find(([, record]) => record.handle === tab)[0];
  f.chrome.tabData.get(tabId).status = "complete";
  f.during("Page.navigate", () => f.pause(DENIED, { target: { tabId } }));
  const reply = await f.ask({ version: 2, action: "cdp", tab, navigation_guard: guardPolicy(), commands: [{ method: "Page.navigate", params: { url: "https://example.com/" } }] });
  assert.deepEqual(reply.embedded_blocked, [DENIED]);
});

test("a stopped page in its own process is embedded, whatever Chrome calls its frame", async t => {
  const f = await extension(t);
  f.during("DOM.focus", async () => {
    f.chrome.debugger.attachChild(ROOT, "child", { targetId: "child-frame", type: "iframe" });
    await new Promise(resolve => setTimeout(resolve, 10));
    f.pause(DENIED, { frameId: "root", target: { ...ROOT, sessionId: "child" } });
  });
  assert.deepEqual((await f.focus()).embedded_blocked, [DENIED]);
});

test("a stopped main frame is still a refusal, on its first request and after a redirect", async t => {
  for (const [name, redirected] of [["first", false], ["redirect", true]]) {
    const f = await extension(t);
    f.during("DOM.focus", async () => {
      if (redirected) {
        f.pause("https://example.com/redirect", { frameId: "root" });
        await new Promise(resolve => setTimeout(resolve, 10));
      }
      f.pause(DENIED, { frameId: "root" });
    });
    const { refused } = await f.focus();
    assert.equal(refused?.reason, "navigation_blocked", name);
    assert.equal(refused.origin, DENIED, name);
    assert.equal("embedded_blocked" in refused, false, name);
    assert.deepEqual(answered(f), redirected ? ["Fetch.continueRequest", "Fetch.failRequest"] : ["Fetch.failRequest"]);
  }
});

test("a stopped main frame wins over a stopped embedded page of the same call", async t => {
  const f = await extension(t);
  f.during("DOM.focus", () => { f.pause("https://ads.example"); f.pause(DENIED, { frameId: "root" }); });
  const { refused } = await f.focus();
  assert.equal(refused?.origin, DENIED);
  assert.equal("embedded_blocked" in refused, false);
});

test("a frame that can't be told from the main one is a refusal", async t => {
  for (const break_ of ["no frame id", "no frame tree"]) {
    const f = await extension(t);
    f.during("DOM.focus", () => f.pause(DENIED, { frameId: break_ === "no frame id" ? null : "embedded" }));
    if (break_ === "no frame tree") f.during("Page.getFrameTree", () => { throw new Error("no tree"); });
    assert.equal((await f.focus()).refused?.reason, "navigation_blocked", break_);
  }
});

test("a form sent into a frame is still a refusal, also when only Chrome's error reports it", async t => {
  for (const [name, act] of [
    ["Fetch", f => f.pause(DENIED, { method: "POST" })],
    ["no method", f => f.pause(DENIED, { method: null })],
    ["session rule", f => f.failed(DENIED, { method: "POST" })],
  ]) {
    const f = await extension(t);
    f.during("DOM.focus", () => act(f));
    const { refused, input } = await f.focus();
    assert.equal(refused?.reason, "navigation_blocked", name);
    assert.equal(refused.origin, DENIED, name);
    assert.equal(input, true, name);
  }
});

test("a session rule's block of an embedded page load is told from other blocks by frame, address and time", async t => {
  for (const [name, options, finishes] of [
    ["reported together", {}, true],
    ["redirected, in Chrome 156", { redirected: true }, true],
    ["a fragment only one report has", { requestUrl: `${DENIED}/page#part` }, true],
    ["a form, redirected in Chrome 156", { redirected: true, method: "POST" }, false],
    ["another site, redirected in Chrome 156", { redirected: true, requestUrl: "https://other.example/page" }, false],
    ["main frame", { frameId: 0 }, false],
    ["no request reported", { method: null }, false],
    ["another address of the site", { requestUrl: `${DENIED}/other` }, false],
    ["too long before", { at: 5000, navigationAt: 7000 }, false],
    ["reported after", { at: 5000, navigationAt: 4000 }, false],
  ]) {
    const f = await extension(t);
    f.during("DOM.focus", () => f.failed(`${DENIED}/page`, options));
    const reply = await f.focus();
    if (finishes) assert.deepEqual(reply.embedded_blocked, [DENIED], name);
    else assert.equal(reply.refused?.reason, "navigation_blocked", name);
  }
});

test("one stopped request explains one of Chrome's errors, in its own frame", async t => {
  for (const [name, frameId] of [["one"], ["again", EMBEDDED], ["another frame", 18]]) {
    const f = await extension(t);
    f.during("DOM.focus", async () => {
      f.pause(`${DENIED}/page`);
      if (!frameId) return;
      await new Promise(resolve => setTimeout(resolve, 30));
      // The same address again, but nobody reported the request's method.
      f.failed(`${DENIED}/page`, { method: null, frameId });
    });
    const reply = await f.focus();
    if (frameId) assert.equal(reply.refused?.reason, "navigation_blocked", name);
    else assert.deepEqual(reply.embedded_blocked, [DENIED], name);
  }
});

test("Chrome's error page in the stopped frame leaves the rest of the tab as it was read", async t => {
  for (const act of [f => f.pause(`${DENIED}/page`), f => f.failed(`${DENIED}/page`), f => f.failed(`${DENIED}/page`, { redirected: true }),
    f => f.failed(`${DENIED}/page`, { frameId: 18 })]) {
    const f = await extension(t);
    let stop = () => act(f);
    f.during("DOM.focus", () => stop());
    const read = await f.read();
    const reply = await f.focus(guardPolicy(), read);
    assert.equal(reply.refused, undefined);
    assert.equal(reply.observer_available, true);
    assert.ok([...f.chrome.tabData.get(2).children.values()].some(frame => frame.errorOccurred));
    assert.equal(reply.interaction_epoch, read.interaction_epoch);
    assert.equal(reply.observer_continuity, read.observer_continuity);
    // The next input of the same click still counts the person's own.
    stop = () => {};
    assert.equal((await f.focus(guardPolicy(), read)).refused, undefined);
    f.chrome.input(2, { type: "keydown" });
    assert.equal((await f.focus(guardPolicy(), read)).refused?.reason, "interaction_epoch_changed");
  }
});

test("a page load stopped as the plan ends is named, and its error page doesn't end the call", async t => {
  // `at` is the moment in the plan's last steps when Chrome reports the stop.
  for (const at of ["as the guard ends", "while the frames are asked", "right after the page is gone"]) {
    const f = await extension(t);
    const seen = await f.read();
    let armed = false;
    f.during("DOM.focus", () => { armed = true; });
    if (at === "as the guard ends") f.during("Fetch.disable", () => { if (armed) f.failed(DENIED); armed = false; });
    else {
      const { sendMessage } = f.chrome.tabs;
      f.chrome.tabs.sendMessage = async (tabId, message, target) => {
        // The main frame is asked first. The embedded page is replaced before its turn.
        const { documentId } = f.chrome.tabData.get(2).children.get(EMBEDDED);
        if (armed && target.documentId !== documentId) {
          armed = false;
          f.failed(DENIED, { reportedAfter: at === "right after the page is gone" ? 40 : 0 });
          await new Promise(resolve => setTimeout(resolve, 30));
        }
        return sendMessage(tabId, message, target);
      };
    }
    const reply = await f.focus(guardPolicy({ settle: { ms: 0, quiet_ms: 60 } }), seen);
    assert.equal(armed, false, at);
    assert.deepEqual(reply.embedded_blocked, [DENIED], at);
    assert.equal(reply.observer_continuity, seen.observer_continuity, at);
  }
});

test("a form stopped as the plan ends is still a refusal", async t => {
  const f = await extension(t);
  let sent = false;
  f.during("DOM.focus", () => { sent = true; });
  f.during("Fetch.disable", () => { if (sent) f.failed(DENIED, { method: "POST" }); sent = false; });
  assert.equal((await f.focus(guardPolicy({ settle: { ms: 0, quiet_ms: 60 } }))).refused?.reason, "navigation_blocked");
});

test("the person's input in a frame counts although its page is stopped right after", async t => {
  const f = await extension(t);
  f.during("DOM.focus", () => { f.chrome.input(2, { type: "keydown" }, EMBEDDED); f.failed(DENIED); });
  assert.equal((await f.focus()).refused?.reason, "interaction_epoch_changed");
});

test("only the error page of the stopped load may be without an observer", async t => {
  for (const [name, act] of [
    ["a page that failed to load", f => f.failed(DENIED, { error: "net::ERR_CONNECTION_REFUSED" })],
    ["a new page in the stopped frame", f => {
      f.failed(DENIED);
      setTimeout(() => {
        f.chrome.embed(2, EMBEDDED, "https://example.com/next");
        const { documentId } = f.chrome.tabData.get(2).children.get(EMBEDDED);
        f.chrome.webNavigation.onCommitted.emit({ tabId: 2, frameId: EMBEDDED, url: "https://example.com/next", documentId });
      }, 30);
    }],
    ["another frame that never had one", f => { f.failed(DENIED); f.chrome.embed(2, 18, "https://example.com/other"); }],
  ]) {
    const f = await extension(t);
    f.during("DOM.focus", () => act(f));
    assert.equal((await f.focus()).refused?.reason, "observer_unavailable", name);
  }
});

test("an approved site that Chrome stops in a frame is neither a refusal nor named", async t => {
  const approved = "https://example.com";
  for (const [frameId, refused] of [[17, undefined], [0, "granted_navigation_blocked"]]) {
    const f = await extension(t);
    f.during("DOM.focus", () => f.failed(`${approved}/ad`, { frameId }));
    const reply = await f.focus();
    assert.equal(reply.refused?.reason, refused);
    assert.equal("embedded_blocked" in reply, false);
  }
});

test("each site is named once, at most eight, and the rest are counted", async t => {
  const f = await extension(t);
  const sites = Array.from({ length: 9 }, (_, i) => `https://ads${i}.example`);
  f.during("DOM.focus", () => { [...sites, ...sites].forEach((site, i) => f.pause(`${site}/${i}`, { frame: 20 + i })); });
  const reply = await f.focus();
  assert.deepEqual(reply.embedded_blocked, sites.slice(0, 8));
  assert.equal(reply.embedded_blocked_more, 1);
});

test("nothing is named once the tab has been taken back, also if it comes again before the reply", async t => {
  for (const returns of [false, true]) {
    const f = await extension(t);
    f.during("DOM.focus", () => f.pause(DENIED));
    const detach = f.chrome.debugger.detach;
    const guarded = [];
    f.chrome.debugger.detach = async target => {
      await detach(target);
      // The first detach ends the read; this one ends the guarded plan.
      if (guarded.push(target) < 2) return;
      const { groupId } = f.chrome.tabData.get(2);
      f.chrome.tabData.get(2).groupId = -1;
      f.chrome.tabs.onMoved.emit(2, { windowId: 3 });
      if (returns) f.chrome.tabData.get(2).groupId = groupId;
    };
    const reply = await f.focus();
    if (returns) assert.equal(reply.refused, undefined);
    else assert.equal(reply.refused?.cancel_cause, "tab_left_group");
    assert.ok(!JSON.stringify(reply).includes("embedded_blocked"), JSON.stringify(reply));
    assert.ok(!JSON.stringify(reply).includes(DENIED));
  }
});

test("a service of the contract before gets the refusal it knows", async t => {
  for (const act of [f => f.pause(DENIED), f => f.failed(DENIED)]) {
    const f = await extension(t, 42);
    f.during("DOM.focus", () => act(f));
    const reply = await f.focus();
    assert.equal(reply.refused?.reason, "navigation_blocked");
    assert.equal(reply.refused.origin, DENIED);
    assert.equal(f.chrome.webRequest.onErrorOccurred.listeners.size, 0);
  }
});

test("the guard's listeners end with it", async t => {
  const f = await extension(t);
  await f.focus();
  assert.equal(f.chrome.webRequest.onErrorOccurred.listeners.size, 0);
});
