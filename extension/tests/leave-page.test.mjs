import assert from "node:assert/strict";
import { test } from "node:test";
import { DEADLINES } from "../errors.mjs";
import { BrowserEvents } from "../events.mjs";
import { NativeBridge } from "../native.mjs";
import { EXTENSION_REVISION } from "../revision.mjs";
import { PopupNavigationRules } from "../popup-navigation-rules.mjs";
import { deferred } from "./fake-chrome.mjs";
import { guardPolicy, press, read, release, route, setup } from "./harness.mjs";

const PAGE = "https://example.com/form";
const NEXT = "https://example.com/next";
const FOREIGN = "Cannot access a chrome-extension:// URL of different extension";

// A handed tab in whose page another extension has a frame, and the extension
// behind its native port.
async function extension(t, contract = EXTENSION_REVISION) {
  const f = await setup();
  f.agent.popupNavigationRules = new PopupNavigationRules(f.chrome, 0);
  new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent).listen();
  const tab = f.chrome.tabData.get(2);
  Object.assign(tab, { url: PAGE, status: "complete" });
  const page = { foreign: true };
  const { attach, sendCommand } = f.chrome.debugger;
  f.chrome.debugger.attach = async (target, version) => {
    await attach(target, version);
    if (page.foreign && tab.url !== "about:blank" || page.always) throw new Error(FOREIGN);
  };
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    const result = await sendCommand(target, method, params);
    if (method === "Page.navigate") { f.chrome.commit(2, params.url); return { frameId: "root", loaderId: "next" }; }
    return result;
  };
  const bridge = new NativeBridge(f.chrome, f.agent);
  bridge.connect();
  const port = f.chrome.ports.at(-1);
  t.after(async () => {
    bridge.drop();
    await bridge.disconnecting;
    for (const tabId of f.agent.lingering.keys()) f.agent.sessionOver(tabId);
  });
  const relay = (id, body) => port.onMessage.emit({ type: "relay", message: { id, epoch: 60, body } });
  port.onMessage.emit({ type: "host_accepted", protocol: 1, epoch: 60 });
  relay(0, { type: "contract", revision: contract });
  let id = 0;
  const ask = async (plan, { attached = async () => {}, dispatched = () => {} } = {}) => {
    const mine = ++id;
    const reply = new Promise(resolve => port.onPost.addListener(({ message }) => {
      if (message.id !== mine) return;
      if (message.body.type === "attached") void attached().then(() => { relay(mine, { type: "dispatch" }); dispatched(() => relay(mine, { type: "cancel" })); });
      if (["completed", "refused", "cancelled"].includes(message.body.type)) resolve(message.body);
    }));
    relay(mine, { type: "attach", route, command: plan });
    const body = await reply;
    return body.type === "refused" ? { refused: JSON.parse(body.reason), body } : { result: body.result, body };
  };
  const { handle } = f.record;
  await ask({ version: 2, action: "claim_tab", tab: handle });
  const cdp = (commands, rest) => ({ version: 2, action: "cdp", tab: handle, commands, ...rest });
  const counters = async () => (await ask(cdp([read]))).refused.page_counters;
  const leave = (page_counters, { url = NEXT, ...rest } = {}) => cdp([{ method: "Page.navigate", params: { url } }],
    { ...page_counters, navigation_guard: guardPolicy(), leave_extension_frame: true, ...rest });
  const left = () => f.chrome.calls.filter(([kind]) => kind === "leavePage").length;
  const sent = method => f.chrome.calls.filter(call => call[0] === "cdp" && call[2] === method).length;
  return { ...f, bridge, port, page, tab, ask, cdp, counters, leave, left, sent };
}

test("a read that another extension's frame stops brings the page's counters and names the way out", async t => {
  const f = await extension(t);
  const { refused } = await f.ask(f.cdp([read]));
  assert.equal(refused.reason, "debugger_busy");
  assert.equal(refused.attach_reason, "extension_frame");
  assert.match(refused.remedy, /ask the person to close that extension's panel on the page, or load the page again with navigate, which loses what's typed into it\.$/);
  assert.deepEqual(refused.page_counters, { interaction_epoch: f.epochs.record(2).epoch, observer_continuity: f.epochs.record(2).continuity });
  assert.equal(f.left(), 0);
});

test("a service of the contract before gets the refusal it knows", async t => {
  const f = await extension(t, 42);
  const { refused } = await f.ask(f.cdp([read]));
  assert.deepEqual(refused, {
    reason: "debugger_busy", attach_failure: "rejection", attach_reason: "extension_frame", extension_revision: 42,
    remedy: "Another extension has a frame open in this page, so this call couldn't use it. Wait a few seconds, then take a snapshot. If it happens again, ask the person to close that extension's panel on the page.",
  });
});

test("a navigation leaves the page through about:blank, once, and is guarded as always", async t => {
  const f = await extension(t);
  const page_counters = await f.counters();
  f.chrome.calls.length = 0;
  const { result, body } = await f.ask(f.leave(page_counters));
  assert.equal(result?.results.length, 1, JSON.stringify(body));
  assert.equal(body.input_dispatched, false);
  assert.equal(f.tab.url, NEXT);
  assert.deepEqual(f.chrome.calls.map(call => call[0] === "cdp" ? call[2] : call[0])
    .filter(step => ["attach", "leavePage", "Fetch.enable", "Page.navigate", "detach"].includes(step)),
  ["attach", "leavePage", "attach", "Fetch.enable", "Page.navigate", "detach"]);
  assert.equal(f.agent.emptied.size, 0, "the exception ends with the navigation");
  // Nothing of this counts as the person's.
  assert.equal(f.epochs.record(2).epoch, page_counters.interaction_epoch);
});

test("a page without a foreign frame by then is not left", async t => {
  const f = await extension(t);
  const page_counters = await f.counters();
  f.page.foreign = false;
  const { result } = await f.ask(f.leave(page_counters));
  assert.equal(result.results.length, 1);
  assert.equal(f.left(), 0);
});

test("the page stays if the person used it, took it back, or another route holds it", async t => {
  for (const [name, act, reason] of [
    ["typed", async f => { f.chrome.input(2, { type: "keydown", code: "KeyA" }); await new Promise(resolve => setTimeout(resolve, 10)); }, "interaction_epoch_changed"],
    ["loaded another page", async f => { f.chrome.commit(2, "https://example.com/other"); await new Promise(resolve => setTimeout(resolve, 10)); }, "observer_unavailable"],
    ["took it back", async f => { f.tab.groupId = -1; }, "tab_not_in_agent_group"],
    ["claim ended", async f => { f.agent.dropClaim(2); }, "tab_not_claimed"],
  ]) {
    const f = await extension(t);
    const page_counters = await f.counters();
    const { refused } = await f.ask(f.leave(page_counters), { attached: () => act(f) });
    assert.ok([reason, "interaction_epoch_changed"].includes(refused?.reason), `${name}: ${JSON.stringify(refused)}`);
    assert.equal(f.left(), 0, name);
    assert.equal("page_left" in refused, false, name);
  }
});

test("nothing but such a navigation can leave a page", async t => {
  const f = await extension(t);
  const page_counters = await f.counters();
  for (const [name, plan] of [
    ["a read", f.cdp([read], { ...page_counters, navigation_guard: guardPolicy(), leave_extension_frame: true })],
    ["a click", f.cdp([press, release], { ...page_counters, navigation_guard: guardPolicy(), leave_extension_frame: true })],
    ["a second command", f.cdp([{ method: "Page.navigate", params: { url: NEXT } }, read], { ...page_counters, navigation_guard: guardPolicy(), leave_extension_frame: true })],
    ["no guard", f.leave(page_counters, { navigation_guard: undefined })],
    ["no counters", f.leave({})],
    ["not true", f.leave(page_counters, { leave_extension_frame: false })],
  ]) assert.equal((await f.ask(JSON.parse(JSON.stringify(plan)))).refused?.reason, "invalid_plan", name);
  for (const [name, plan] of [
    ["a snapshot", f.cdp([read])],
    ["a click", f.cdp([press, release], page_counters)],
    ["typing", f.cdp([{ method: "Input.insertText", params: { text: "x" } }], page_counters)],
    ["a navigation that doesn't ask for it", f.cdp([{ method: "Page.navigate", params: { url: NEXT } }], { ...page_counters, navigation_guard: guardPolicy() })],
  ]) assert.equal((await f.ask(plan)).refused?.attach_reason, "extension_frame", name);
  assert.equal(f.left(), 0);
});

test("an address that only names a part of the open page doesn't lose the page", async t => {
  for (const [url, leaves] of [[`${PAGE}#part`, false], [`${PAGE}#`, false], [PAGE, true], [`${NEXT}#part`, true]]) {
    const f = await extension(t);
    const { refused } = await f.ask(f.leave(await f.counters(), { url }));
    assert.equal(f.left(), leaves ? 1 : 0, url);
    assert.equal(refused?.attach_reason, leaves ? undefined : "extension_frame", url);
    if (!leaves) assert.match(refused.remedy, /navigate.*leave that part out\.$/);
  }
});

test("a second failure to attach says that the tab is empty, and only a guarded navigate can go on", async t => {
  const f = await extension(t);
  const page_counters = await f.counters();
  f.page.always = true;
  const { refused, body } = await f.ask(f.leave(page_counters));
  assert.equal(refused.reason, "debugger_busy");
  assert.equal(refused.page_left, true);
  assert.equal(body.detached, true);
  assert.equal(f.left(), 1, "only once");
  assert.equal(f.agent.active.size, 0);
  f.page.always = false;
  const navigate = rest => f.cdp([{ method: "Page.navigate", params: { url: NEXT } }], rest);
  assert.equal((await f.ask(navigate())).refused?.reason, "observer_unavailable", "without the guard");
  assert.equal((await f.ask(f.cdp([press, release], { interaction_epoch: 0, observer_continuity: 0 }))).refused?.reason, "observer_unavailable");
  assert.equal((await f.ask(navigate({ navigation_guard: guardPolicy() }))).result?.results.length, 1);
  assert.equal(f.tab.url, NEXT);
  assert.equal(f.left(), 1);
});

test("the emptied tab's exception ends with whatever else happens to the tab", async t => {
  for (const [name, act] of [
    ["selected", async f => f.chrome.tabs.onActivated.emit({ tabId: 2, windowId: 3 })],
    ["blank page loaded again", async f => f.chrome.commit(2, "about:blank")],
    ["other blank page without an event", async f => { f.tab.documentId = "another"; }],
    ["claimed again", async f => { f.agent.dropClaim(2); await f.ask({ version: 2, action: "claim_tab", tab: f.record.handle }); }],
    ["connected again", async f => { f.agent.clearClaims(); await f.ask({ version: 2, action: "claim_tab", tab: f.record.handle }); }],
  ]) {
    const f = await extension(t);
    const page_counters = await f.counters();
    f.page.always = true;
    assert.equal((await f.ask(f.leave(page_counters))).refused.page_left, true, name);
    f.page.always = false;
    await act(f);
    const { refused } = await f.ask(f.cdp([{ method: "Page.navigate", params: { url: NEXT } }], { navigation_guard: guardPolicy() }));
    assert.equal(refused?.reason, "observer_unavailable", name);
    assert.equal(f.sent("Page.navigate"), 0, name);
  }
});

test("a person who takes over while the page is left keeps the tab", async t => {
  const f = await extension(t);
  const page_counters = await f.counters();
  const { update } = f.chrome.tabs;
  f.chrome.tabs.update = async (...args) => { const result = await update(...args); f.chrome.tabs.onActivated.emit({ tabId: 2, windowId: 3 }); return result; };
  const { refused } = await f.ask(f.leave(page_counters));
  assert.equal(refused?.reason, "observer_unavailable");
  assert.equal(refused.page_left, true);
  assert.equal(f.sent("Page.navigate"), 0);
});

test("a page that doesn't close in time is reported as still there", { timeout: 20000 }, async t => {
  const f = await extension(t);
  const page_counters = await f.counters();
  f.chrome.tabs.update = async () => ({});
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const reply = f.ask(f.leave(page_counters));
  const now = performance.now.bind(performance);
  let ahead = 0;
  t.mock.method(performance, "now", () => now() + ahead);
  let done = false;
  void reply.finally(() => { done = true; });
  while (!done) { await new Promise(resolve => setImmediate(resolve)); ahead += 50; t.mock.timers.tick(50); }
  const { refused } = await reply;
  assert.equal(refused.reason, "debugger_busy");
  assert.match(refused.remedy, /didn't close in time/);
  assert.equal("page_left" in refused, false);
  assert.equal(f.agent.emptied.size, 0);
  assert.equal(f.sent("Page.navigate"), 0);
});

test("a refused tab update leaves the page and says what a read says", async t => {
  const f = await extension(t);
  const page_counters = await f.counters();
  f.chrome.tabs.update = async () => { throw new Error("Tabs cannot be edited right now (user may be dragging a tab)."); };
  const { refused } = await f.ask(f.leave(page_counters));
  assert.equal(refused.attach_reason, "extension_frame");
  assert.equal("page_left" in refused, false);
  assert.equal(f.agent.emptied.size, 0);
});

test("a cancel while the debugger attaches again waits until the tab is free", async t => {
  const f = await extension(t);
  const page_counters = await f.counters();
  const { attach } = f.chrome.debugger;
  const gate = deferred();
  const attaching = deferred();
  let cancel;
  f.chrome.debugger.attach = async (target, version) => {
    if (f.tab.url !== "about:blank") return attach(target, version);
    attaching.resolve();
    return gate.promise;
  };
  const reply = f.ask(f.leave(page_counters), { dispatched: send => { cancel = send; } });
  await attaching.promise;
  let answered = false;
  void reply.finally(() => { answered = true; });
  f.chrome.calls.length = 0;
  cancel();
  await new Promise(resolve => setTimeout(resolve, 20));
  assert.equal(answered, false, "Chrome can still attach");
  gate.resolve();
  assert.equal((await reply).body.type, "cancelled");
  assert.equal(f.chrome.calls.filter(([kind]) => kind === "detach").length, 1);
  assert.equal(f.agent.active.size, 0);
  assert.equal(f.sent("Page.navigate"), 0);
});

test("an attach that times out after the page was left says so and keeps the connection", async t => {
  const f = await extension(t);
  const page_counters = await f.counters();
  const { attach } = f.chrome.debugger;
  const gate = deferred();
  const attaching = deferred();
  f.chrome.debugger.attach = async (target, version) => {
    if (f.tab.url !== "about:blank") return attach(target, version);
    attaching.resolve();
    return gate.promise;
  };
  const reply = f.ask(f.leave(page_counters));
  while (!f.left()) await new Promise(resolve => setImmediate(resolve));
  await attaching.promise;
  await new Promise(resolve => setTimeout(resolve, DEADLINES.attach + 100));
  gate.resolve();
  const { refused, body } = await reply;
  assert.equal(refused.reason, "attach_deadline");
  assert.equal(refused.page_left, true);
  assert.equal(body.detached, true);
  assert.equal(f.agent.active.size, 0);
  assert.notEqual(f.bridge.port, null);
});

test("a frame that comes during a read costs no agent the connection", async t => {
  // Chrome ends the session itself and refuses ours. Its notice comes before that, after
  // it, or not at all.
  for (const [name, notice] of [["before", 0], ["after", 120], ["never", undefined]]) {
    await t.test(name, async t => {
      const f = await extension(t);
      f.page.foreign = false;
      const { detach } = f.chrome.debugger;
      let refusals = 0, ended = false;
      f.chrome.debugger.detach = async target => {
        await detach(target);
        if (ended && notice === undefined && refusals > 2) throw new Error(`Debugger is not attached to the tab with id: ${target.tabId}.`);
        if (ended) { refusals++; throw new Error(FOREIGN); }
      };
      const arrive = () => {
        f.page.foreign = ended = true;
        const tell = () => f.chrome.debugger.onDetach.emit({ tabId: 2 }, "target_closed");
        if (notice === 0) tell();
        else if (notice) setTimeout(tell, notice);
      };
      const { sendCommand } = f.chrome.debugger;
      f.chrome.debugger.sendCommand = async (...command) => {
        const result = await sendCommand(...command);
        if (!ended) arrive();
        return result;
      };
      const { result, refused } = await f.ask(f.cdp([read]));
      // What was read before the frame came is still true, unless the session ended in the
      // middle of the read.
      if (notice === 0) assert.ok(refused, JSON.stringify(result));
      else assert.ok(result, JSON.stringify(refused));
      assert.equal(refusals > 0, notice !== 0);
      assert.equal(f.bridge.port, f.port, "still connected");
      assert.equal(f.agent.active.size, 0);
      assert.equal((await f.ask(f.cdp([read]))).refused.attach_reason, "extension_frame");
    });
  }
});

test("Chrome can say that a session has ended before it has answered our request for it", async t => {
  const f = await extension(t);
  f.page.foreign = false;
  const { attach, detach } = f.chrome.debugger;
  let ended = false;
  f.chrome.debugger.attach = async (...args) => {
    await attach(...args);
    if (ended) return;
    f.page.foreign = ended = true;
    f.chrome.debugger.onDetach.emit({ tabId: 2 }, "target_closed");
  };
  f.chrome.debugger.detach = async target => {
    await detach(target);
    if (ended) throw new Error(FOREIGN);
  };
  const started = performance.now();
  const { refused, body } = await f.ask(f.cdp([read]));
  assert.ok(performance.now() - started < 1000, "nothing is left to end");
  assert.equal(refused.cancel_cause, "debugger_detached");
  assert.equal(body.detached, true);
  assert.equal(f.bridge.port, f.port, "still connected");
  assert.equal(f.agent.active.size, 0);
  assert.equal((await f.ask(f.cdp([read]))).refused.attach_reason, "extension_frame");
});

// In the very moment that the frame comes, Chrome can still accept our attach. Then it
// neither ends that session nor lets us end it until the frame is gone.
async function stuck(t) {
  const f = await extension(t);
  f.page.foreign = false;
  const { attach, detach, sendCommand } = f.chrome.debugger;
  let session = false;
  f.chrome.debugger.attach = async target => {
    await attach(target);
    if (session) throw new Error(`Another debugger is already attached to the tab with id: ${target.tabId}.`);
    session = true;
  };
  f.chrome.debugger.detach = async target => {
    await detach(target);
    if (f.page.foreign) throw new Error(FOREIGN);
    if (!session) throw new Error(`Debugger is not attached to the tab with id: ${target.tabId}.`);
    session = false;
  };
  f.chrome.debugger.sendCommand = async (...command) => {
    if (f.page.arrives) f.page.foreign = true;
    if (f.page.foreign) throw new Error(FOREIGN);
    return sendCommand(...command);
  };
  f.page.arrives = true;
  const started = performance.now();
  const { refused, result } = await f.ask(f.cdp([read]));
  assert.ok(refused || result.results[0].error, JSON.stringify(result));
  assert.ok(performance.now() - started < 2000, "nobody waits for that tab");
  f.page.arrives = false;
  assert.equal(f.bridge.port, f.port, "still connected");
  assert.equal(f.agent.active.size, 0);
  assert.equal((await f.ask(f.cdp([read]))).refused.attach_reason, "extension_frame");
  assert.equal(session, true);
  return { ...f, attached: () => session };
}

test("a session that Chrome neither ends nor lets us end costs no agent the connection", async t => {
  const f = await stuck(t);
  f.page.foreign = false;
  // The next plan takes the session over and ends it with its own.
  const { result, refused } = await f.ask(f.cdp([read]));
  assert.ok(result, JSON.stringify(refused));
  assert.equal(f.attached(), false);
});

test("such a session is ended when the frame is gone, also without another plan", { timeout: 10000 }, async t => {
  const f = await stuck(t);
  f.page.foreign = false;
  while (f.attached()) await new Promise(resolve => setTimeout(resolve, 50));
  assert.equal(f.agent.lingering.size, 0);
});

test("a refusal that says nothing about the session doesn't end the asking", { timeout: 10000 }, async t => {
  const f = await stuck(t);
  const { detach } = f.chrome.debugger;
  let refused = 0;
  f.chrome.debugger.detach = async target => {
    if (refused++) return detach(target);
    throw new Error("Internal error.");
  };
  f.page.foreign = false;
  while (f.attached()) await new Promise(resolve => setTimeout(resolve, 50));
  assert.equal(refused, 2);
  assert.equal(f.agent.lingering.size, 0);
});

test("such a session isn't asked for any more once Chrome has ended it", async t => {
  const f = await stuck(t);
  assert.equal(f.agent.lingering.size, 1);
  f.chrome.debugger.onDetach.emit({ tabId: 2 }, "target_closed");
  assert.equal(f.agent.lingering.size, 0);
});

test("a session that Chrome never ends gives up the connection as before", async t => {
  const f = await extension(t);
  f.page.foreign = false;
  f.chrome.debugger.detach = async () => { throw new Error("Chrome detach failed"); };
  const dropped = deferred();
  const drop = f.bridge.drop.bind(f.bridge);
  f.bridge.drop = (...port) => { drop(...port); dropped.resolve(); };
  void f.ask(f.cdp([read]));
  await dropped.promise;
  assert.equal(f.bridge.port, null);
});
