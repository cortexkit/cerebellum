import assert from "node:assert/strict";
import { test } from "node:test";
import { NativeBridge, byteLength, chunks, CHUNK_BYTES, MAX_MESSAGE_BYTES } from "../native.mjs";
import { DETACH_MS } from "../errors.mjs";
import { EXTENSION_REVISION } from "../revision.mjs";
import { BrowserEvents } from "../events.mjs";
import { guardPolicy, setup, route, read, release, turn } from "./harness.mjs";
import { deferred } from "./fake-chrome.mjs";
import { readFileSync } from "node:fs";

// Frames the native host's Rust tests also check, so both ends of the native
// port are held to the same bytes rather than to their own idea of them.
const hostWire = JSON.parse(readFileSync(new URL("./native-host-wire.json", import.meta.url), "utf8"));

function waitBody(port, type, id) {
  const matches = frame => frame.message?.body.type === type && (id === undefined || frame.message.id === id);
  const existing = port.sent.find(matches);
  if (existing) return Promise.resolve(existing.message.body);
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => { port.onPost.removeListener(listener); reject(new Error(`missing ${type}`)); }, 2000);
    const listener = frame => { if (matches(frame)) { clearTimeout(timer); port.onPost.removeListener(listener); resolve(frame.message.body); } };
    port.onPost.addListener(listener);
  });
}

async function native(t) {
  const f = await setup();
  const bridge = new NativeBridge(f.chrome, f.agent);
  bridge.connect();
  const port = f.chrome.ports.at(-1);
  port.onMessage.emit({ type: "host_accepted", protocol: 1, epoch: 50 });
  port.onMessage.emit({ type: "relay", message: { id: 0, epoch: 50, body: { type: "contract", revision: EXTENSION_REVISION } } });
  await f.run({ version: 2, action: "claim_tab", tab: f.record.handle });
  t.after(async () => { bridge.drop(); await bridge.disconnecting; });
  const send = (id, body, epoch = 50, to = port) => to.onMessage.emit({ type: "relay", message: { id, epoch, body } });
  const attach = (id, command) => send(id, { type: "attach", route, command });
  const invoke = async (id, command) => { attach(id, command); await waitBody(port, "attached", id); send(id, { type: "dispatch" }); return waitBody(port, "completed", id); };
  return { ...f, bridge, port, send, attach, invoke };
}

test("native bridge observes Attach Dispatch and detached terminal completion", async t => {
  const f = await native(t);
  f.chrome.calls.length = 0;
  f.attach(1, f.cdp([read]));
  assert.deepEqual(await waitBody(f.port, "attached", 1), { type: "attached", extension_revision: EXTENSION_REVISION });
  assert.equal(f.chrome.calls.some(call => call[0] === "cdp"), false);
  f.send(1, { type: "dispatch" });
  const reply = await waitBody(f.port, "completed", 1);
  assert.equal(reply.detached, true);
  assert.equal(reply.input_dispatched, false);
  assert.deepEqual(reply.result.results, [{ result: { method: read.method } }]);
  assert.deepEqual(f.port.sent.map(frame => frame.message.body.type), ["attached", "dispatched", "completed"]);
  assert.equal(f.chrome.calls.filter(call => call[0] === "detach").length, 1);
});

test("native plan-level method refusals use the refusal path before attach", async t => {
  const f = await native(t);
  f.chrome.calls.length = 0;
  f.attach(1, f.cdp([{ method: "Target.createTarget", params: {} }]));
  const refusal = await waitBody(f.port, "refused", 1);
  assert.equal(JSON.parse(refusal.reason).reason, "unsupported_cdp_method");
  assert.equal(refusal.detached, true);
  assert.equal(f.chrome.calls.some(call => call[0] === "attach"), false);
});

test("native refused replies hide a popup destination if it leaves custody during detach", async t => {
  const f = await native(t);
  t.after(() => f.agent.popupNavigationRules.active?.close());
  const exposed = { id: 7, openerTabId: 2, windowId: 3, groupId: -1 };
  f.chrome.tabData.set(7, exposed);
  const popup = await f.tabs.join(7, "handed");
  await f.run({ version: 2, action: "claim_tab", tab: popup.handle });
  const { interaction_epoch } = await f.fresh();
  const privateUrl = "https://private.example/path";
  const send = f.chrome.debugger.sendCommand;
  const detach = f.chrome.debugger.detach;
  f.chrome.debugger.sendCommand = (target, method, params) => {
    if (method === "DOM.focus") {
      f.chrome.webNavigation.onErrorOccurred.emit({ tabId: 7, url: privateUrl, error: "net::ERR_BLOCKED_BY_CLIENT" });
    }
    return send(target, method, params);
  };
  f.chrome.debugger.detach = target => {
    exposed.groupId = -1; // Chrome need not deliver a membership event before the reply.
    return detach(target);
  };
  f.attach(1, { ...f.cdp([{ method: "DOM.focus", params: { backendNodeId: 7 } }]), interaction_epoch, navigation_guard: guardPolicy({ origins: ["https://example.com", new URL(privateUrl).origin] }) });
  await waitBody(f.port, "attached", 1);
  f.send(1, { type: "dispatch" });
  const refusal = await waitBody(f.port, "refused", 1);
  assert.equal(refusal.input_dispatched, true);
  assert.deepEqual(JSON.parse(refusal.reason), {
    reason: "navigation_blocked", remedy: "Chrome stopped a navigation. Take a snapshot to see what the tab shows. Don't repeat an action that was already sent.",
    navigation_dispatched: false, input_dispatched: true, extension_revision: EXTENSION_REVISION,
  });
});

test("native refused replies hide a popup destination after it leaves and rejoins during the action", async t => {
  const f = await native(t);
  t.after(() => f.agent.popupNavigationRules.active?.close());
  new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent).listen();
  const exposed = { id: 7, openerTabId: 2, windowId: 3, groupId: -1 };
  f.chrome.tabData.set(7, exposed);
  const popup = await f.tabs.join(7, "handed");
  await f.run({ version: 2, action: "claim_tab", tab: popup.handle });
  const { interaction_epoch } = await f.fresh();
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    if (method === "DOM.focus") {
      const browserGroup = f.tabs.groups.latest().id;
      exposed.groupId = -1;
      f.chrome.tabs.onUpdated.emit(7, { groupId: -1 }, { ...exposed });
      const returned = await f.tabs.join(7, "handed");
      await f.run({ version: 2, action: "claim_tab", tab: returned.handle });
      assert.equal(exposed.groupId, browserGroup);
      f.chrome.webNavigation.onErrorOccurred.emit({ tabId: 7, url: "https://private.example/path", error: "net::ERR_BLOCKED_BY_CLIENT" });
    }
    return send(target, method, params);
  };
  f.attach(1, { ...f.cdp([{ method: "DOM.focus", params: { backendNodeId: 7 } }]), interaction_epoch, navigation_guard: guardPolicy({ origins: ["https://example.com", "https://private.example"] }) });
  await waitBody(f.port, "attached", 1);
  f.send(1, { type: "dispatch" });
  const refusal = await waitBody(f.port, "refused", 1);
  assert.equal(refusal.input_dispatched, true);
  assert.deepEqual(JSON.parse(refusal.reason), {
    reason: "navigation_blocked", remedy: "Chrome stopped a navigation. Take a snapshot to see what the tab shows. Don't repeat an action that was already sent.",
    navigation_dispatched: false, input_dispatched: true, extension_revision: EXTENSION_REVISION,
  });
});

test("native refused replies hide a popup destination after a withdrawal seen only in rule queries", async t => {
  const f = await native(t);
  t.after(() => f.agent.popupNavigationRules.active?.close());
  const exposed = { id: 7, openerTabId: 2, windowId: 3, groupId: -1 };
  f.chrome.tabData.set(7, exposed);
  const popup = await f.tabs.join(7, "handed");
  await f.run({ version: 2, action: "claim_tab", tab: popup.handle });
  const { interaction_epoch } = await f.fresh();
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = (target, method, params) => {
    if (method === "DOM.focus") {
      f.chrome.webNavigation.onErrorOccurred.emit({ tabId: 7, url: "https://private.example/path", error: "net::ERR_BLOCKED_BY_CLIENT" });
      exposed.groupId = f.tabs.groups.latest().id;
    }
    return send(target, method, params);
  };
  f.attach(1, { ...f.cdp([{ method: "DOM.focus", params: { backendNodeId: 7 } }]), interaction_epoch, navigation_guard: guardPolicy({ origins: ["https://example.com", "https://private.example"] }) });
  await waitBody(f.port, "attached", 1);
  // Both the rule inventory and the live query see the tab outside the group,
  // but no membership event updates its handover record.
  exposed.groupId = -1;
  f.send(1, { type: "dispatch" });
  const refusal = await waitBody(f.port, "refused", 1);
  assert.equal(refusal.input_dispatched, true);
  assert.deepEqual(JSON.parse(refusal.reason), {
    reason: "navigation_blocked", remedy: "Chrome stopped a navigation. Take a snapshot to see what the tab shows. Don't repeat an action that was already sent.",
    navigation_dispatched: false, input_dispatched: true, extension_revision: EXTENSION_REVISION,
  });
});

for (const rejected of [false, true]) test(`native settle gives no popup details after ${rejected ? "a rejected tab lookup" : "an observed withdrawal"}`, async t => {
  const f = await native(t);
  t.after(() => f.agent.popupNavigationRules.active?.close());
  f.chrome.tabData.set(7, { id: 7, openerTabId: 2, windowId: 3, groupId: -1 });
  const popup = await f.tabs.join(7, "handed");
  await f.run({ version: 2, action: "claim_tab", tab: popup.handle });
  const { interaction_epoch } = await f.fresh();
  let checkingEligibility = false;
  const eligible = f.tabs.eligible.bind(f.tabs);
  f.tabs.eligible = async tabId => {
    checkingEligibility = true;
    try { return await eligible(tabId); }
    finally { checkingEligibility = false; }
  };
  let dispatched = false;
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = (target, method, params) => {
    if (method === "DOM.focus") dispatched = true;
    return send(target, method, params);
  };
  const get = f.chrome.tabs.get;
  const custodyBefore = f.tabs.custodyGeneration;
  let settleReads = 0;
  f.chrome.tabs.get = async tabId => {
    const tab = await get(tabId);
    // Only the settle poll sees the acted-on tab outside the group. The
    // subsequent popup block can still be attributed to a claimed descendant.
    if (tabId !== 2 || !dispatched || checkingEligibility) return tab;
    settleReads++;
    f.chrome.webNavigation.onErrorOccurred.emit({ tabId: 7, url: "https://private.example/path", error: "net::ERR_BLOCKED_BY_CLIENT" });
    if (rejected) throw new Error("No tab with id: 2");
    return { ...tab, groupId: -1, status: "complete" };
  };
  f.attach(1, { ...f.cdp([{ method: "DOM.focus", params: { backendNodeId: 7 } }]), interaction_epoch, navigation_guard: guardPolicy({ origins: ["https://example.com", "https://private.example"] }) });
  await waitBody(f.port, "attached", 1);
  f.send(1, { type: "dispatch" });
  const refusal = await waitBody(f.port, "refused", 1);
  assert.equal(settleReads, 1);
  assert.equal(refusal.input_dispatched, true);
  if (rejected) {
    assert.deepEqual(JSON.parse(refusal.reason), {
      reason: "tab_not_in_agent_group",
      input_dispatched: true, extension_revision: EXTENSION_REVISION,
    });
    assert.ok(f.tabs.custodyGeneration > custodyBefore, "the rejected poll invalidated custody");
    return;
  }
  assert.deepEqual(JSON.parse(refusal.reason), {
    reason: "navigation_blocked", remedy: "Chrome stopped a navigation. Take a snapshot to see what the tab shows. Don't repeat an action that was already sent.",
    navigation_dispatched: false, input_dispatched: true, extension_revision: EXTENSION_REVISION,
  });
});

for (const breakInCustody of ["reuse inventory", "group update hint"]) {
  test(`native refused replies hide a popup destination after a ${breakInCustody}`, async t => {
    const f = await native(t);
    t.after(() => f.agent.popupNavigationRules.active?.close());
    const exposed = { id: 7, openerTabId: 2, windowId: 3, groupId: -1 };
    f.chrome.tabData.set(7, exposed);
    const popup = await f.tabs.join(7, "handed");
    await f.run({ version: 2, action: "claim_tab", tab: popup.handle });
    const { interaction_epoch } = await f.fresh();
    const command = { ...f.cdp([{ method: "DOM.focus", params: { backendNodeId: 7 } }]), interaction_epoch, navigation_guard: guardPolicy({ origins: ["https://example.com", "https://private.example"] }) };
    let inventories = 0;
    const groupId = f.tabs.groups.latest().id;
    if (breakInCustody === "reuse inventory") {
      await f.invoke(1, command);
      const previous = f.agent.popupNavigationRules.active;
      assert.equal(previous.leased, false);
      const query = f.chrome.tabs.query;
      f.chrome.tabs.query = async options => {
        if (Object.keys(options).length === 0 && ++inventories === 1) {
          // Only the reuse sample sees the withdrawal. The fresh arm and all
          // other reads see the same tab in the group as in the previous plan.
          exposed.groupId = -1;
          const sample = await query(options);
          exposed.groupId = groupId;
          setImmediate(() => void previous.close());
          return sample;
        }
        return query(options);
      };
    } else {
      new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent).listen();
    }
    const send = f.chrome.debugger.sendCommand;
    f.chrome.debugger.sendCommand = (target, method, params) => {
      if (method === "DOM.focus") {
        if (breakInCustody === "group update hint") f.chrome.tabGroups.onUpdated.emit({ id: groupId });
        f.chrome.webNavigation.onErrorOccurred.emit({ tabId: 7, url: "https://private.example/path", error: "net::ERR_BLOCKED_BY_CLIENT" });
      }
      return send(target, method, params);
    };
    f.attach(2, command);
    await waitBody(f.port, "attached", 2);
    f.send(2, { type: "dispatch" });
    const refusal = await waitBody(f.port, "refused", 2);
    if (breakInCustody === "reuse inventory") assert.equal(inventories, 2, "the reuse probe was followed by a fresh arm");
    assert.equal(refusal.input_dispatched, true);
    assert.deepEqual(JSON.parse(refusal.reason), {
      reason: "navigation_blocked", remedy: "Chrome stopped a navigation. Take a snapshot to see what the tab shows. Don't repeat an action that was already sent.",
      navigation_dispatched: false, input_dispatched: true, extension_revision: EXTENSION_REVISION,
    });
  });
}

test("native cancellation during attach waits for detachment and dispatches nothing", async t => {
  const f = await native(t);
  const pause = deferred();
  f.chrome.debugger.attach = () => pause.promise;
  f.attach(1, f.cdp([read]));
  await turn();
  f.send(1, { type: "cancel" });
  pause.resolve();
  const cancelled = await waitBody(f.port, "cancelled", 1);
  assert.equal(cancelled.detached, true);
  assert.equal(cancelled.input_dispatched, false);
  assert.equal(f.chrome.calls.some(call => call[0] === "cdp"), false);
  assert.equal(f.chrome.calls.filter(call => call[0] === "detach").length, 1);
});

test("native replies chunk escaped Unicode and stop on cancellation", async t => {
  const f = await native(t);
  f.chrome.debugger.sendCommand = async () => ({ data: ('"\\😀').repeat(180000) });
  f.attach(1, f.cdp([read]));
  await waitBody(f.port, "attached", 1);
  f.send(1, { type: "dispatch" });
  await waitBody(f.port, "reply_chunk", 1);
  f.send(1, { type: "cancel" });
  const cancelled = await waitBody(f.port, "cancelled", 1);
  assert.equal(cancelled.detached, true);
  await turn();
  assert.equal(f.port.sent.some(frame => frame.message.body.type === "reply_end"), false);
  const count = f.port.sent.length;
  await turn();
  assert.equal(f.port.sent.length, count);
  assert.ok(f.port.sent.every(frame => byteLength(frame) <= MAX_MESSAGE_BYTES));
});

test("native complete chunk stream reconstructs exact serialized result", async t => {
  const f = await native(t);
  const data = "雪😀\\\"".repeat(150000);
  f.chrome.debugger.sendCommand = async () => ({ data });
  f.attach(1, f.cdp([read]));
  await waitBody(f.port, "attached", 1);
  f.send(1, { type: "dispatch" });
  const end = await waitBody(f.port, "reply_end", 1);
  assert.equal(end.detached, true);
  const bodies = f.port.sent.map(frame => frame.message.body);
  const start = bodies.find(body => body.type === "reply_start");
  const received = bodies.filter(body => body.type === "reply_chunk");
  assert.deepEqual(received.map(chunk => chunk.sequence), received.map((_, i) => i));
  const text = received.map(chunk => chunk.data).join("");
  assert.equal(byteLength(text), start.bytes);
  assert.equal(JSON.parse(text).results[0].result.data, data);
  assert.ok(received.every(chunk => byteLength(chunk.data) <= CHUNK_BYTES));
  assert.ok(f.port.sent.every(frame => byteLength(frame) <= MAX_MESSAGE_BYTES));
});

test("native withdrawal during chunks yields no ReplyEnd or further content", async t => {
  const f = await native(t);
  f.chrome.debugger.sendCommand = async () => ({ data: "x".repeat(1100000) });
  f.attach(1, f.cdp([read]));
  await waitBody(f.port, "attached", 1);
  f.send(1, { type: "dispatch" });
  await waitBody(f.port, "reply_chunk", 1);
  f.chrome.tabData.get(2).groupId = -1;
  const refused = await waitBody(f.port, "refused", 1);
  assert.equal(refused.detached, true);
  assert.equal(f.port.sent.some(frame => frame.message.body.type === "reply_end"), false);
});

test("native reconnect is a new epoch and never replays an old dispatch", async t => {
  const f = await native(t);
  const fresh = await f.fresh();
  const pause = deferred();
  const sendCommand = f.chrome.debugger.sendCommand;
  let dispatches = 0;
  const cleanup = [];
  f.chrome.debugger.sendCommand = async (...args) => {
    if (args[1] !== "Input.dispatchMouseEvent") return sendCommand(...args);
    if (args[2].type === "mouseReleased") {
      const { timestamp: _timestamp, ...releaseParams } = args[2];
      cleanup.push(releaseParams);
      return sendCommand(...args);
    }
    dispatches += 1;
    await pause.promise;
    return sendCommand(...args);
  };
  f.attach(1, f.input(fresh.interaction_epoch));
  await waitBody(f.port, "attached", 1);
  f.send(1, { type: "dispatch" });
  await turn();
  assert.equal(dispatches, 1);
  f.port.onDisconnect.emit();
  await f.bridge.disconnecting;
  f.bridge.connect();
  const next = f.chrome.ports.at(-1);
  next.onMessage.emit({ type: "host_accepted", protocol: 1, epoch: 51 });
  f.send(1, { type: "dispatch" }, 50, next);
  f.send(2, { type: "attach", route, command: f.cdp([read]) }, 50, next);
  pause.resolve();
  await turn();
  assert.equal(dispatches, 1);
  assert.deepEqual(cleanup, [release.params]);
  assert.equal(next.sent.length, 0);
  assert.equal(f.agent.connectionEpoch, 51);
  assert.equal(f.agent.baselines.size, 0);
});

test("native disconnect reads runtime.lastError before releasing the connection", async t => {
  const f = await native(t);
  let reads = 0;
  let inDisconnect = false;
  Object.defineProperty(f.chrome.runtime, "lastError", { get() {
    assert.equal(inDisconnect, true);
    reads++;
    return { message: "Native host has exited." };
  } });
  inDisconnect = true;
  f.port.onDisconnect.emit();
  inDisconnect = false;
  assert.equal(reads, 1);
  assert.equal(f.bridge.port, null);
  assert.equal(f.bridge.epoch, null);
  await f.bridge.disconnecting;
  assert.equal(f.agent.connectionEpoch, null);
  assert.equal(f.chrome.calls.some(call => call[0] === "alarm" && call[1] === "agent-reconnect"), true);
});

test("duplicate invocation and duplicate Dispatch are never executed twice", async t => {
  const f = await native(t);
  await f.invoke(1, f.cdp([read]));
  const before = f.chrome.calls.filter(call => call[0] === "cdp").length;
  f.attach(1, f.cdp([read]));
  f.send(1, { type: "dispatch" });
  await turn();
  assert.equal(f.chrome.calls.filter(call => call[0] === "cdp").length, before);
});

test("Goodbye releases handed claims and keeps the tab grouped", async t => {
  const f = await native(t);
  const handle = f.record.handle;
  f.send(0, { type: "goodbye", route });
  await turn();
  assert.equal(f.chrome.tabData.has(1), true);
  assert.equal(f.chrome.tabData.has(2), true);
  assert.equal(f.chrome.tabData.get(2).groupId, f.tabs.groups.latest().id);
  assert.equal(f.tabs.tabs.get(2)?.handle, handle);
  assert.equal(f.agent.claims.size, 0);
});

test("chunk splitter never splits astral Unicode or exceeds the UTF-8 cap", () => {
  const text = "a".repeat(CHUNK_BYTES - 1) + "😀雪";
  const parts = [...chunks(text)];
  assert.equal(parts.join(""), text);
  assert.ok(parts.every(part => byteLength(part) <= CHUNK_BYTES));
  assert.equal(parts[1], "😀雪");
});


// A read whose attach Chrome hasn't answered when the 5 seconds for it end.
async function lateAttach(t) {
  const f = await native(t);
  const answer = deferred();
  f.chrome.debugger.attach = () => answer.promise;
  t.mock.timers.enable({ apis: ["setTimeout"] });
  f.attach(1, f.cdp([read]));
  await turn();
  t.mock.timers.tick(5001);
  await turn();
  assert.equal(f.bridge.port, f.port, "the connection ended while Chrome could still answer");
  assert.equal(f.port.sent.some(frame => ["refused", "cancelled"].includes(frame.message.body.type)), false);
  return { ...f, answer };
}

const terminal = (f, type) => f.port.sent.find(frame => frame.message.body.type === type)?.message.body;

test("native attach deadline reports unresolved detachment and drops the port after the wait for Chrome", async t => {
  const f = await lateAttach(t);
  t.mock.timers.tick(DETACH_MS);
  await turn();
  const refusal = terminal(f, "refused");
  assert.equal(JSON.parse(refusal.reason).reason, "attach_deadline");
  assert.equal(refusal.detached, false);
  assert.equal(f.bridge.port, null);
  f.answer.resolve();
  await turn();
  assert.ok(f.chrome.calls.some(call => call[0] === "detach"));
  assert.equal(f.chrome.calls.some(call => call[0] === "cdp"), false);
});

for (const outcome of ["attaches", "rejects"]) for (const cancel of [false, true]) {
  test(`native attach deadline keeps the port if Chrome ${outcome} late${cancel ? ", and a cancel gets its proof" : ""}`, async t => {
    const f = await lateAttach(t);
    if (cancel) f.send(1, { type: "cancel" });
    t.mock.timers.tick(DETACH_MS - 1);
    await turn();
    if (outcome === "attaches") f.answer.resolve(); else f.answer.reject(new Error("Chrome answered late"));
    await turn();
    assert.equal((terminal(f, "refused") ?? terminal(f, "cancelled")).detached, true);
    assert.equal(f.bridge.port, f.port);
    assert.equal(f.bridge.entries.size, 0);
    assert.equal(f.agent.active.size, 0);
    assert.equal(f.chrome.calls.filter(call => call[0] === "detach").length, outcome === "attaches" ? 1 : 0);
    assert.equal(f.chrome.calls.some(call => call[0] === "cdp"), false);
  });
}

for (const finishes of [true, false]) {
  test(`native cancellation waits for a slow detach${finishes ? "" : ", but not forever"}`, async t => {
    const f = await native(t);
    f.attach(1, f.cdp([read]));
    await waitBody(f.port, "attached", 1);
    const answer = deferred();
    f.chrome.debugger.detach = () => answer.promise;
    t.mock.timers.enable({ apis: ["setTimeout"] });
    f.send(1, { type: "cancel" });
    await turn();
    t.mock.timers.tick(DETACH_MS - 1);
    await turn();
    assert.equal(f.bridge.port, f.port);
    assert.equal(terminal(f, "cancelled"), undefined, "the tab was reported free too early");
    if (finishes) answer.resolve(); else t.mock.timers.tick(1);
    await turn();
    assert.equal(terminal(f, "cancelled")?.detached, finishes ? true : undefined);
    assert.equal(f.bridge.port, finishes ? f.port : null);
    answer.resolve();
    await turn();
  });
}

test("native dispatch deadline detaches without sending any command", async t => {
  const f = await native(t);
  t.mock.timers.enable({ apis: ["setTimeout"] });
  f.attach(1, f.cdp([read]));
  await turn();
  t.mock.timers.tick(5001);
  await turn();
  const refusal = f.port.sent.find(frame => frame.message.body.type === "refused").message.body;
  assert.equal(JSON.parse(refusal.reason).reason, "dispatch_deadline");
  assert.equal(refusal.detached, true);
  assert.equal(f.chrome.calls.some(call => call[0] === "cdp"), false);
});

test("native reply deadline cancels a stalled press and sends only its cleanup release", async t => {
  const f = await native(t);
  const fresh = await f.fresh();
  const pause = deferred();
  let calls = 0;
  const cleanup = [];
  const sendCommand = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (...args) => {
    if (args[1] !== "Input.dispatchMouseEvent") return sendCommand(...args);
    if (args[2].type === "mouseReleased") {
      const { timestamp: _timestamp, ...releaseParams } = args[2];
      cleanup.push(releaseParams);
      return sendCommand(...args);
    }
    calls += 1;
    return pause.promise;
  };
  t.mock.timers.enable({ apis: ["setTimeout"] });
  f.attach(1, f.input(fresh.interaction_epoch));
  await turn();
  f.send(1, { type: "dispatch" });
  await turn();
  assert.equal(calls, 1);
  t.mock.timers.tick(30001);
  await turn();
  const refusal = f.port.sent.find(frame => frame.message.body.type === "refused").message.body;
  assert.equal(JSON.parse(refusal.reason).reason, "reply_deadline");
  assert.equal(refusal.detached, true);
  assert.equal(refusal.input_dispatched, true);
  pause.resolve({});
  await turn();
  assert.equal(calls, 1);
  assert.deepEqual(cleanup, [release.params]);
});

test("native bridge answers the native host's own frames for a first open_tab without closing the port", async t => {
  const f = await setup();
  const bridge = new NativeBridge(f.chrome, f.agent);
  bridge.connect();
  const port = f.chrome.ports.at(-1);
  t.after(async () => { bridge.drop(); await bridge.disconnecting; });
  let disconnected = false;
  port.onDisconnect.addListener(() => { disconnected = true; });
  const [accepted, contract, attach, dispatch] = hostWire.host_to_extension;
  port.onMessage.emit(accepted);
  port.onMessage.emit(contract);
  port.onMessage.emit(attach);
  await waitBody(port, "attached", 1);
  port.onMessage.emit(dispatch);
  const completed = await waitBody(port, "completed", 1);
  assert.equal(disconnected, false);
  assert.deepEqual(port.sent.slice(0, 2), hostWire.extension_to_host);
  assert.equal(completed.detached, true);
  assert.equal(typeof completed.result.tab, "string");
  assert.equal(completed.result.connection_epoch, hostWire.epoch);
});

// Cerebellum refuses any reply whose contract revision is missing or too low for
// the operation, so every terminal reply shape must carry it.
test("completed, chunked and refused replies all carry the contract revision", async t => {
  const f = await native(t);
  assert.ok(Number.isSafeInteger(EXTENSION_REVISION) && EXTENSION_REVISION > 0);
  const completed = await f.invoke(1, f.cdp([read]));
  assert.equal(completed.result.extension_revision, EXTENSION_REVISION);
  assert.deepEqual(completed.result.results, [{ result: { method: read.method } }]);

  f.attach(2, f.cdp([{ method: "Target.createTarget", params: {} }]));
  const refusal = JSON.parse((await waitBody(f.port, "refused", 2)).reason);
  assert.equal(refusal.reason, "unsupported_cdp_method");
  assert.equal(refusal.extension_revision, EXTENSION_REVISION);

  f.chrome.debugger.sendCommand = async () => ({ data: "x".repeat(1100000) });
  f.attach(3, f.cdp([read]));
  await waitBody(f.port, "attached", 3);
  f.send(3, { type: "dispatch" });
  await waitBody(f.port, "reply_end", 3);
  const text = f.port.sent.filter(frame => frame.message.id === 3 && frame.message.body.type === "reply_chunk").map(frame => frame.message.body.data).join("");
  assert.equal(JSON.parse(text).extension_revision, EXTENSION_REVISION);
});
