import assert from "node:assert/strict";
import { test } from "node:test";
import { start } from "../service-worker.mjs";
import { deferred, fakeChrome } from "./fake-chrome.mjs";
import { guardPolicy, press, read, release, route, turn } from "./harness.mjs";

const FOCUS = "Emulation.setFocusEmulationEnabled";
const TAB = 2;
const terminal = body => ["refused", "completed", "cancelled"].includes(body.type);
const scope = { frame_id: "root", loader_id: "loader", session_id: "root" };
const focus = { method: FOCUS, params: { enabled: true }, ...scope };
const look = { method: "Page.getLayoutMetrics", params: {}, ...scope };
const pause = milliseconds => new Promise(resolve => setTimeout(resolve, milliseconds));

// The whole extension behind its native port. Like Chrome, the page gets focus
// when a plan turns emulation on, and loses it when the debugger detaches.
async function fixture(t, child) {
  const chrome = fakeChrome();
  Object.assign(chrome.tabData.get(TAB), { url: "https://example.com/private?token=1", status: "complete", title: "Secret" });
  chrome.webNavigation.getAllFrames = async ({ tabId }) => [{ frameId: 0, parentFrameId: -1, url: chrome.tabData.get(tabId)?.url, documentId: `document-${tabId}` },
    ...(child ? [{ frameId: 4, parentFrameId: 0, url: child.url, documentId: "child-document" }] : [])];
  const page = { emulated: false, focused: 0, blurred: 0, attached: false, onFocus() {} };
  const { attach, detach, sendCommand } = chrome.debugger;
  chrome.debugger.attach = async (...args) => { page.attached = true; return attach.apply(chrome.debugger, args); };
  const lose = () => {
    if (page.emulated) page.blurred += 1;
    page.emulated = page.attached = false;
  };
  chrome.debugger.detach = async (...args) => { lose(); return detach.apply(chrome.debugger, args); };
  chrome.debugger.sendCommand = async (target, method, params) => {
    const result = await sendCommand.call(chrome.debugger, target, method, params);
    if (method === FOCUS && !page.emulated) {
      page.emulated = true;
      page.focused += 1;
      page.onFocus();
    }
    return result;
  };
  const { agent, bridge, tabs } = start(chrome);
  await turn();
  const port = chrome.ports.at(-1);
  port.onMessage.emit({ type: "host_accepted", protocol: 1, epoch: 50 });
  t.after(async () => {
    if (bridge.port) bridge.drop();
    await bridge.disconnecting;
    await agent.popupNavigationRules.active?.close();
  });
  let id = 0;
  const send = (id, body) => port.onMessage.emit({ type: "relay", message: { id, epoch: 50, body } });
  const next = (id, wanted) => new Promise(resolve => {
    const matches = frame => frame.message?.id === id && wanted(frame.message.body);
    const existing = port.sent.find(matches);
    if (existing) return resolve(existing.message.body);
    const listener = frame => {
      if (!matches(frame)) return;
      port.onPost.removeListener(listener);
      resolve(frame.message.body);
    };
    port.onPost.addListener(listener);
  });
  const invoke = async (command, owner = route) => {
    const call = ++id;
    send(call, { type: "attach", route: owner, command: { version: 2, ...command } });
    const first = await next(call, body => body.type === "attached" || terminal(body));
    if (first.type !== "attached") return first;
    send(call, { type: "dispatch" });
    return next(call, terminal);
  };
  const record = await tabs.join(TAB, "handed");
  assert.equal((await invoke({ action: "claim_tab", tab: record.handle })).type, "completed");
  if (child) await chrome.scripting.executeScript({ target: { tabId: TAB, frameIds: [4] } });
  const { interaction_epoch, observer_continuity } = (await invoke({ action: "cdp", tab: record.handle, commands: [read] })).result;
  const plan = (focus_hold, commands) => invoke({ action: "cdp", tab: record.handle, interaction_epoch, observer_continuity,
    navigation_guard: guardPolicy({ settle: { ms: 200, quiet_ms: 5 } }), commands, ...(focus_hold ? { focus_hold } : {}) });
  const begin = async () => {
    const reply = await plan("begin", [focus]);
    assert.equal(reply.type, "completed", JSON.stringify(reply));
    assert.equal(page.emulated, true, "the first plan leaves the page focused");
  };
  const lost = async () => {
    assert.equal(page.attached, false, "the debugger is detached");
    assert.equal(agent.focusHolds.size, 0);
    assert.equal([...agent.active].some(state => state.tabId === TAB), false, "nothing still counts as running");
    page.focused = 0;
    const reply = await plan("end", [focus, press, release]);
    assert.equal(reply.type, "refused");
    assert.equal(reply.input_dispatched, false);
    assert.equal(page.focused, 0, "a late plan never focuses the page again");
  };
  return { chrome, agent, bridge, tabs, port, page, record, invoke, plan, begin, lost, send, nextId: () => ++id };
}

const reason = reply => JSON.parse(reply.reason).reason;

test("the plans of one call give the page focus once, and the last one ends it", async t => {
  const f = await fixture(t);
  await f.begin();
  assert.equal((await f.plan("keep", [look])).type, "completed");
  assert.equal((await f.plan("keep", [look, look])).type, "completed");
  assert.equal((await f.plan("end", [focus, look])).type, "completed");
  assert.deepEqual([f.page.focused, f.page.blurred], [1, 1]);
  assert.equal(f.chrome.calls.filter(([name]) => name === "attach").length, 2, "the read before it and one for the call");
  await f.lost();
});

test("plans that don't share an attachment focus the page every time", async t => {
  const f = await fixture(t);
  for (const commands of [[focus], [focus, look]]) assert.equal((await f.plan(undefined, commands)).type, "completed");
  assert.deepEqual([f.page.focused, f.page.blurred], [2, 2]);
});

test("a focus hold survives a refused detach and ends after the next plan attaches", async t => {
  const f = await fixture(t);
  await f.begin();
  const detach = f.chrome.debugger.detach;
  f.chrome.debugger.detach = async () => { throw new Error("Temporary detach refusal"); };
  await f.agent.endFocus(TAB);
  assert.ok(f.agent.focusHolds.has(TAB));
  assert.equal(f.page.emulated, true);

  f.chrome.debugger.detach = detach;
  assert.equal((await f.plan(undefined, [look])).type, "completed");
  assert.equal(f.agent.focusHolds.has(TAB), false);
  assert.equal(f.page.emulated, false);
  assert.equal(f.agent.lingering.has(TAB), false);
});

test("a focus hold stays parked while Chrome has not answered detach", async t => {
  const f = await fixture(t);
  await f.begin();
  const answer = deferred();
  const detach = f.chrome.debugger.detach;
  f.chrome.debugger.detach = async (...args) => { await answer.promise; return detach(...args); };
  try {
    await f.agent.endFocus(TAB);
    assert.ok(f.agent.focusHolds.has(TAB));
    assert.equal(f.page.emulated, true);
  } finally {
    answer.resolve();
    await turn();
  }
  assert.equal(f.agent.focusHolds.has(TAB), false);
  assert.equal(f.page.emulated, false);
  assert.equal(f.agent.lingering.has(TAB), false);
});

test("the first plan waits for one request the page starts when it gets focus", async t => {
  const f = await fixture(t);
  let answered = false;
  f.page.onFocus = () => {
    const event = (method, params) => f.chrome.debugger.onEvent.emit({ tabId: TAB }, method, params);
    event("Network.requestWillBeSent", { requestId: "refetch", type: "Fetch" });
    setTimeout(() => { answered = true; event("Network.loadingFinished", { requestId: "refetch" }); }, 80);
  };
  await f.begin();
  assert.equal(answered, true, "the data the page loaded on focus arrived before the plan ended");
});

test("nothing a finished plan set up outlives it on a kept attachment", async t => {
  const f = await fixture(t);
  await f.begin();
  const fetch = f.chrome.calls.filter(([name, , method]) => name === "cdp" && method.startsWith("Fetch.")).map(call => call[2]);
  assert.deepEqual(fetch, ["Fetch.enable", "Fetch.disable"]);
  assert.equal(f.agent.inputRoute(TAB), null, "a tab the page opens now is not this plan's popup");
  // The person's own input still stops the call while the page is held.
  f.chrome.input(TAB, { type: "keydown", code: "KeyA" });
  const reply = await f.plan("end", [focus, press, release]);
  assert.equal(reply.type, "refused");
  assert.equal(reason(reply), "interaction_epoch_changed");
  assert.equal(f.page.attached, false);
});

test("a kept attachment still sees frames in other processes", async t => {
  const child = { id: "child", parentId: "root", loaderId: "child-loader", url: "https://frame.example/" };
  const f = await fixture(t, child);
  // Chrome announces a child session once for each attachment.
  let announced = false;
  const { attach, sendCommand } = f.chrome.debugger;
  f.chrome.debugger.attach = async (...args) => { announced = false; return attach(...args); };
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    if (target.sessionId === "s1" && method === "Page.getFrameTree") return { frameTree: { frame: child } };
    if (method === "Target.setAutoAttach" && !target.sessionId && !announced) {
      announced = true;
      f.chrome.debugger.attachChild({ tabId: TAB }, "s1", { type: "iframe", targetId: "child" });
    }
    return sendCommand(target, method, params);
  };
  await f.begin();
  const reply = await f.plan("keep", [{ method: "Page.getFrameTree", params: {} }]);
  assert.equal(reply.type, "completed", JSON.stringify(reply));
  assert.equal(reply.result.frame_mappings.find(frame => frame.frame_id === "child")?.session_id, "child");
});

test("a plan that Chrome answers with an error keeps the attachment; a refused one ends it", async t => {
  const f = await fixture(t);
  await f.begin();
  const sendCommand = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    if (method === "DOM.getContentQuads") throw new Error(JSON.stringify({ code: -32000, message: "No node with given id found" }));
    return sendCommand(target, method, params);
  };
  const failed = await f.plan("keep", [{ method: "DOM.getContentQuads", params: { backendNodeId: 9 }, ...scope }]);
  assert.deepEqual(failed.result.results, [{ error: { code: -32000, message: "No node with given id found" } }]);
  assert.equal(f.page.emulated, true, "the replacement can be looked up in the same view of the page");
  const refused = await f.plan("keep", [{ ...look, loader_id: "another" }]);
  assert.equal(reason(refused), "frame_stale");
  await f.lost();
});

test("cerebellum ends the hold of its own tab when no plan follows", async t => {
  const f = await fixture(t);
  await f.begin();
  const foreign = { ...route, channel: route.channel + 1 };
  await f.invoke({ action: "release_focus", tab: f.record.handle }, foreign);
  assert.equal(f.page.attached, true, "another route can't end it");
  assert.equal((await f.invoke({ action: "release_focus", tab: f.record.handle })).type, "completed");
  await f.lost();
  assert.equal((await f.invoke({ action: "release_focus", tab: f.record.handle })).type, "completed", "and saying so again is harmless");
});

test("status and another tab's plans leave the hold alone; an ordinary plan on the tab ends it", async t => {
  const f = await fixture(t);
  f.chrome.tabData.set(5, { id: 5, windowId: 3, groupId: -1, active: false, url: "https://other.example/" });
  const other = await f.tabs.join(5, "handed");
  const foreign = { ...route, channel: route.channel + 1 };
  await f.invoke({ action: "claim_tab", tab: other.handle }, foreign);
  await f.begin();
  assert.equal((await f.invoke({ action: "status" })).type, "completed");
  assert.equal((await f.invoke({ action: "cdp", tab: other.handle, commands: [read] }, foreign)).type, "completed");
  assert.equal(f.agent.focusHolds.size, 1, "two agents can work side by side");
  assert.equal((await f.plan(undefined, [look])).type, "completed");
  await f.lost();
});

for (const [name, end] of [
  ["the tab leaves the Agent group", f => {
    f.chrome.tabData.get(TAB).groupId = -1;
    f.chrome.tabs.onUpdated.emit(TAB, { groupId: -1 }, { ...f.chrome.tabData.get(TAB) });
  }],
  ["the tab is closed", f => { f.chrome.tabData.delete(TAB); f.chrome.tabs.onRemoved.emit(TAB); }],
  ["the agent gives the tab back", f => f.invoke({ action: "release_tab", tab: f.record.handle })],
  ["the agent closes its session", f => f.invoke({ action: "close" })],
  ["the agent's route ends", f => f.send(0, { type: "goodbye", route })],
  ["the person or DevTools detaches the debugger", f => {
    f.page.attached = f.page.emulated = false;
    f.chrome.debugger.onDetach.emit({ tabId: TAB }, "canceled_by_user");
  }],
  ["no plan follows for two seconds", () => pause(2100)],
]) {
  test(`the hold ends when ${name}`, async t => {
    const f = await fixture(t);
    await f.begin();
    await end(f);
    await pause(20);
    await f.lost();
  });
}

test("the hold ends when a running plan is cancelled", async t => {
  const f = await fixture(t);
  await f.begin();
  const id = f.nextId();
  f.send(id, { type: "attach", route, command: { version: 2, action: "cdp", tab: f.record.handle, focus_hold: "keep", commands: [look] } });
  await turn();
  f.send(id, { type: "cancel" });
  await pause(20);
  await f.lost();
});

test("the hold ends when the connection to cerebellum drops", async t => {
  const f = await fixture(t);
  await f.begin();
  f.bridge.drop();
  await f.bridge.disconnecting;
  assert.equal(f.page.attached, false);
  assert.equal(f.agent.focusHolds.size, 0);
  assert.equal(f.agent.active.size, 0);
});

test("the plans of one call can't keep the page focused for more than twenty seconds", async t => {
  const f = await fixture(t);
  await f.begin();
  f.agent.focusHolds.get(TAB).focusHeldSince -= 20000;
  assert.equal((await f.plan("keep", [look])).type, "completed");
  await f.lost();
});

test("a hold needs a known word, and only page plans can carry one", async t => {
  const f = await fixture(t);
  assert.equal(reason(await f.plan("forever", [look])), "invalid_plan");
  assert.equal(reason(await f.invoke({ action: "claim_tab", tab: f.record.handle, focus_hold: "begin" })), "invalid_plan");
});

test("a command the navigation guard needs is named when Chrome rejects it", async t => {
  const f = await fixture(t);
  const sendCommand = f.chrome.debugger.sendCommand;
  for (const [error, message] of [
    [JSON.stringify({ code: -32601, message: "'Fetch.enable' wasn't found" }), "'Fetch.enable' wasn't found"],
    ["Debugger is not attached to the tab with id: 2.", "The debugger was detached from the tab"],
    ["https://example.com/private", "Chrome debugger command failed"],
  ]) {
    f.chrome.debugger.sendCommand = async (target, method, params) => {
      if (method === "Fetch.enable") throw new Error(error);
      return sendCommand(target, method, params);
    };
    const reply = await f.plan(undefined, [focus]);
    const detail = JSON.parse(reply.reason);
    assert.equal(detail.reason, "cdp_error");
    assert.equal(detail.command_error.method, "Fetch.enable");
    assert.equal(detail.command_error.message, message);
  }
});

test("a hold that Chrome is slow to end delays the next plan by two seconds at most", async t => {
  const f = await fixture(t);
  await f.begin();
  const answer = deferred();
  f.chrome.debugger.detach = () => answer.promise;
  const attaches = () => f.chrome.calls.filter(call => call[0] === "attach").length;
  const before = attaches();
  t.mock.timers.enable({ apis: ["setTimeout"] });
  f.send(f.nextId(), { type: "attach", route, command: { version: 2, action: "cdp", tab: f.record.handle, commands: [look] } });
  await turn();
  t.mock.timers.tick(1999);
  await turn();
  assert.equal(attaches(), before);
  t.mock.timers.tick(1);
  await turn();
  assert.equal(attaches(), before + 1);
  answer.resolve();
  await turn();
});
