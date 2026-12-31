import assert from "node:assert/strict";
import { test } from "node:test";
import { PRACTICE_URL } from "../demo-plans.mjs";
import { start } from "../service-worker.mjs";
import { deferred, Event, fakeChrome } from "./fake-chrome.mjs";
import { turn } from "./harness.mjs";

const waitFor = async (check, message) => {
  const until = performance.now() + 2000;
  while (!check() && performance.now() < until) await turn();
  assert.ok(check(), message);
};

function browser() {
  const chrome = fakeChrome();
  let nextWindow = 20;
  chrome.windows.get = async id => ({ id, left: 0, top: 0, width: 1024, height: 768 });
  chrome.windows.create = async options => {
    const id = nextWindow++;
    const tab = { id, windowId: id, groupId: -1, url: options.url, active: true };
    chrome.calls.push(["newWindow", options]);
    chrome.tabData.set(id, tab);
    return { id, tabs: [tab] };
  };
  const create = chrome.tabs.create;
  chrome.tabs.create = async options => {
    if (options.url !== chrome.runtime.getURL("welcome.html")) return create(options);
    chrome.calls.push(["welcome", options.url]);
  };
  const sender = { id: chrome.runtime.id, url: chrome.runtime.getURL("welcome.html"), frameId: 0, tab: { id: 1, windowId: 3 } };
  return { chrome, sender };
}

async function fixture(t) {
  const { chrome, sender } = browser();
  const w = start(chrome);
  await waitFor(() => chrome.ports.length > 0);
  const port = chrome.ports[0];
  t.after(() => w.bridge.drop());
  const message = (payload, from = sender) => new Promise(resolve => {
    const listeners = [...chrome.runtime.onMessage.listeners];
    if (!listeners.map(listener => listener(payload, from, resolve)).includes(true)) resolve(undefined);
  });
  const arm = async () => {
    assert.equal(await message({ kind: "demo-start" }), true);
    return w.demo.session;
  };
  const action = tabId => chrome.action.onClicked.emit(chrome.tabData.get(tabId));
  const inspectAttach = (tabId, kind = "attach") => chrome.calls.filter(([name, target]) => name === kind && target.tabId === tabId);
  const setReadGate = () => {
    const entered = deferred();
    const release = deferred();
    const original = chrome.debugger.sendCommand;
    chrome.debugger.sendCommand = async (target, method, params) => {
      const reply = await original.call(chrome.debugger, target, method, params);
      if (method === "Accessibility.getFullAXTree") {
        entered.resolve();
        await release.promise;
      }
      return reply;
    };
    t.after(release.resolve);
    return { entered, release };
  };
  const running = async () => {
    const gate = setReadGate();
    const run = await arm();
    action(run.tabId);
    await Promise.race([gate.entered.promise, waitFor(() => chrome.calls.some(call => call[2] === "Accessibility.getFullAXTree"), "the shared read starts")]);
    assert.equal(w.tabs.tabs.get(run.tabId)?.demoGroup?.demoTab, run.tabId);
    return { run, ...gate };
  };
  const accept = () => port.onMessage.emit({ type: "host_accepted", protocol: 1, epoch: 51 });
  return { ...w, chrome, sender, message, arm, action, inspectAttach, running, accept, port };
}

function noDemoStorage(f, run) {
  assert.equal(f.chrome.localStore.agentGroupRecord, undefined);
  return Promise.all(["agentGroup", "agentHandles"].map(async key => {
    const data = (await f.chrome.storage.session.get(key))[key];
    assert.ok(!JSON.stringify(data ?? null).includes("demo-tab"), `${key} has no demo handle`);
    assert.ok(!data?.groups?.some(group => group.id === run.record?.groupId), `${key} has no demo group`);
  }));
}

test("the demo will not open while a service is connected", async t => {
  const f = await fixture(t);
  f.accept();
  assert.equal(await f.message({ kind: "demo-start" }), false);
  assert.equal(f.chrome.calls.some(([name]) => name === "newWindow"), false);
});

test("an accepted service waits for the demo return before its first real plan", async t => {
  const f = await fixture(t);
  const { run, release } = await f.running();
  const prepare = f.agent.prepare.bind(f.agent);
  let realPlan;
  f.agent.prepare = async (route, plan, epoch, ...rest) => {
    if (epoch === 51) realPlan = { group: f.chrome.tabData.get(run.tabId).groupId, demoAttached: [...f.agent.active].some(state => state.epoch === run.epoch && state.attached) };
    return prepare(route, plan, epoch, ...rest);
  };
  f.accept();
  const send = body => f.port.onMessage.emit({ type: "relay", message: { id: 1, epoch: 51, body } });
  send({ type: "attach", route: { channel: 1, epoch: 1 }, command: { version: 2, action: "status" } });
  await turn();
  assert.equal(realPlan, undefined, "the first real plan may not reach Agent.prepare during cleanup");
  release.resolve();
  await waitFor(() => f.port.sent.some(frame => frame.message?.body?.type === "attached"));
  assert.deepEqual(realPlan, { group: -1, demoAttached: false });
  send({ type: "dispatch" });
  await waitFor(() => f.port.sent.some(frame => frame.message?.body?.type === "completed"));
  await noDemoStorage(f, run);
});

test("only the exact practice address is eligible before attach", async t => {
  const f = await fixture(t);
  for (const bad of ["http://cortexkit.io/extension-demo", "https://cortexkit.io.example/extension-demo", `${PRACTICE_URL}/`, `${PRACTICE_URL}?lookalike`]) {
    const run = await f.arm();
    f.chrome.tabData.get(run.tabId).url = bad;
    f.action(run.tabId);
    await waitFor(() => !f.demo.session);
    assert.equal(f.inspectAttach(run.tabId).length, 0, bad);
    assert.equal(f.chrome.tabData.get(run.tabId).groupId, -1, bad);
  }
});

test("a demo document with a child frame refuses before attach", async t => {
  const f = await fixture(t);
  const run = await f.arm();
  f.chrome.embed(run.tabId, 17, PRACTICE_URL);
  f.action(run.tabId);
  await waitFor(() => !f.demo.session);
  assert.equal(f.inspectAttach(run.tabId).length, 0);
});

test("a change to another path ends a running demo, even in the same document", async t => {
  const f = await fixture(t);
  const { run, release } = await f.running();
  const url = "https://cortexkit.io/not-the-demo";
  f.chrome.webNavigation.onHistoryStateUpdated.emit({ tabId: run.tabId, frameId: 0, url, documentId: run.documentId });
  assert.ok(run.halted, "the navigation ended the demo before the pending read could return");
  release.resolve();
  await waitFor(() => !f.demo.session);
  assert.equal(f.chrome.tabData.get(run.tabId).groupId, -1);
  await noDemoStorage(f, run);
});

test("only the extension welcome page and the toolbar in its practice tab can start the demo", async t => {
  const f = await fixture(t);
  const start = { kind: "demo-start" };
  for (const sender of [
    { ...f.sender, id: "other-extension" },
    { ...f.sender, url: PRACTICE_URL },
    { ...f.sender, url: f.chrome.runtime.getURL("demo.html") },
    { ...f.sender, frameId: 2 },
  ]) {
    assert.equal(await f.message(start, sender), undefined);
  }
  assert.equal(await f.message({ ...start, tab: 1 }), undefined);
  assert.equal(f.demo.session, undefined);
  f.chrome.tabData.get(2).url = PRACTICE_URL;
  f.action(2);
  await waitFor(() => f.tabs.tabs.has(2));
  assert.equal(f.inspectAttach(2).length, 0, "toolbar in an unarmed practice tab is only real handover");
  const run = await f.arm();
  f.chrome.contextMenus.onClicked.emit({ menuItemId: "agent-handover" }, f.chrome.tabData.get(run.tabId));
  await turn();
  assert.equal(run.running, undefined, "the context menu cannot supply the toolbar gesture");
  assert.equal(f.chrome.tabData.get(run.tabId).groupId, -1);
  await f.demo.stop();
});

test("a practice tab already handed over for real is not adopted or released by the demo", async t => {
  const f = await fixture(t);
  const run = await f.arm();
  const real = await f.tabs.join(run.tabId, "handed");
  f.action(run.tabId);
  await waitFor(() => !f.demo.session);
  assert.equal(f.tabs.tabs.get(run.tabId), real);
  assert.equal(f.chrome.tabData.get(run.tabId).groupId, real.groupId);
  assert.equal(f.inspectAttach(run.tabId).length, 0);
});

test("person input stops every remaining plan, and the next toolbar click returns the same tab", async t => {
  const f = await fixture(t);
  const { run, release } = await f.running();
  f.chrome.input(run.tabId, { type: "pointerdown", target: { localName: "main" } });
  await waitFor(() => run.halted, "the existing sentinel noticed the person");
  assert.equal(run.progress.step, 6);
  release.resolve();
  await run.running;
  assert.equal(f.chrome.tabData.get(run.tabId).groupId, run.record.groupId);
  assert.ok(f.inspectAttach(run.tabId, "detach").length > 0);
  assert.equal([...f.agent.active].some(state => state.epoch === run.epoch && state.attached), false);
  const count = f.inspectAttach(run.tabId).length;
  await turn();
  assert.equal(f.inspectAttach(run.tabId).length, count);
  f.action(run.tabId);
  await waitFor(() => !f.demo.session);
  assert.equal(f.chrome.tabData.get(run.tabId).groupId, -1);
  assert.equal(run.progress.step, 7);
  await noDemoStorage(f, run);
});

test("closing the list window releases the tab without waiting for another toolbar click", async t => {
  const f = await fixture(t);
  const { run, release } = await f.running();
  f.chrome.windows.onRemoved.emit(run.panelId);
  assert.ok(run.halted);
  release.resolve();
  await waitFor(() => !f.demo.session);
  assert.equal(f.chrome.tabData.get(run.tabId).groupId, -1);
  assert.equal(f.agent.active.size, 0);
  await noDemoStorage(f, run);
});

test("closing the practice tab ends the demo and drops its claim", async t => {
  const f = await fixture(t);
  const { run, release } = await f.running();
  f.chrome.tabData.delete(run.tabId);
  f.chrome.tabs.onRemoved.emit(run.tabId);
  assert.ok(run.halted);
  release.resolve();
  await waitFor(() => !f.demo.session);
  assert.equal(f.tabs.tabs.has(run.tabId), false);
  assert.equal(f.agent.claims.has(run.tabId), false);
  assert.equal(f.agent.active.size, 0);
  await noDemoStorage(f, run);
});

test("a restarted browser returns only the exact practice tab from a restored Fonso group before serving the toolbar or service", async () => {
  const { chrome } = browser();
  chrome.groups.set(8, { id: 8, windowId: 3, title: "Fonso", color: "blue" });
  Object.assign(chrome.tabData.get(1), { groupId: 8, url: PRACTICE_URL });
  Object.assign(chrome.tabData.get(2), { groupId: 8, url: `${PRACTICE_URL}/other` });
  chrome.tabData.set(3, { id: 3, windowId: 3, groupId: -1, url: "https://example.com/" });
  const ungrouper = chrome.tabs.ungroup;
  const pending = deferred();
  chrome.tabs.ungroup = async id => { await pending.promise; return ungrouper(id); };
  const w = start(chrome);
  chrome.runtime.onStartup.emit();
  chrome.action.onClicked.emit(chrome.tabData.get(3));
  await turn();
  assert.equal(chrome.ports.length, 0);
  assert.equal(chrome.tabData.get(3).groupId, -1);
  pending.resolve();
  await waitFor(() => chrome.ports.length && w.tabs.tabs.has(3));
  assert.equal(chrome.tabData.get(1).groupId, -1);
  assert.equal(chrome.tabData.get(2).groupId, 8);
  assert.equal(w.tabs.tabs.has(1), false);
  assert.equal(w.tabs.tabs.has(2), false);
  assert.equal(w.demo.session, undefined);
  w.bridge.drop();
});

test("welcome opens only for a normal fresh install without a connected service", async () => {
  for (const [reason, installType, connected, expected] of [
    ["install", "normal", false, true],
    ["install", "normal", true, false],
    ["install", "development", false, false],
    ["install", "admin", false, false],
    ["update", "normal", false, false],
  ]) {
    const { chrome } = browser();
    chrome.management = { async getSelf() { return { installType }; } };
    const w = start(chrome);
    chrome.runtime.onInstalled.emit({ reason });
    await waitFor(() => chrome.ports.length === 1);
    const frame = connected ? { type: "host_accepted", protocol: 1, epoch: 51 } : { type: "host_refused" };
    chrome.ports[0].onMessage.emit(frame);
    await turn();
    assert.equal(chrome.calls.some(([name]) => name === "welcome"), expected, [reason, installType, connected].join(" "));
    w.bridge.drop();
  }
});

test("a port from the practice page cannot ask the demo to run or steer it", async t => {
  const f = await fixture(t);
  const run = await f.arm();
  const port = { name: "demo-view", sender: { ...f.sender, url: PRACTICE_URL }, onMessage: new Event(), onDisconnect: new Event() };
  f.chrome.runtime.onConnect.emit(port);
  port.onMessage.emit({ kind: "demo-start", commands: [{ method: "Page.navigate" }] });
  assert.equal(f.demo.ports.size, 0);
  assert.equal(run.running, undefined);
  await f.demo.stop();
});
