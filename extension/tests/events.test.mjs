import assert from "node:assert/strict";
import { test } from "node:test";
import { BrowserEvents } from "../events.mjs";
import { route, setup, turn } from "./harness.mjs";
import { Refusal } from "../errors.mjs";
import { start } from "../service-worker.mjs";
import { deferred, fakeChrome } from "./fake-chrome.mjs";

function listen(f) {
  const events = new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent);
  events.remember({ id: 1, windowId: 3, active: true });
  events.listen();
  return events;
}

test("explicit popup open creates a background grouped tab without changing focus", async () => {
  const f = await setup();
  const events = listen(f);
  const create = f.chrome.tabs.create;
  f.chrome.tabs.create = async options => {
    const tab = await create(options);
    tab.openerTabId = options.openerTabId;
    f.chrome.tabs.onCreated.emit(tab);
    return tab;
  };
  const reply = await f.run({ version: 2, action: "open_tab", url: "http://localhost/popup", opener_tab: f.record.handle });
  const tab = await f.tabs.resolve(reply.tab);
  await turn();
  const createCall = f.chrome.calls.find(call => call[0] === "create");
  assert.deepEqual(createCall[1], { url: "http://localhost/popup", active: false, openerTabId: 2, windowId: 3 });
  assert.equal(f.chrome.tabData.get(tab.tabId).groupId, f.tabs.groups.latest().id);
  assert.equal(f.chrome.calls.some(call => call[0] === "restoreTab" || call[0] === "restoreWindow"), false);
  assert.equal(events.focusedWindow, 3);
  assert.equal(events.popupSources.size, 0);
});

test("an opened tab is no pop-up in either order of Chrome's events, and its id is forgotten when it closes", async () => {
  for (const creationFirst of [true, false]) {
    const f = await setup();
    const events = listen(f);
    const opened = await f.run({ version: 2, action: "open_tab", opener_tab: f.record.handle });
    const { tabId } = await f.tabs.resolve(opened.tab);
    // An agent's click on the opener is running, so a new tab would count as its pop-up.
    f.agent.inputRoute = () => "2:1";
    const reports = [
      () => f.chrome.tabs.onCreated.emit({ id: tabId, openerTabId: 2, windowId: 3, active: false }),
      () => f.chrome.webNavigation.onCreatedNavigationTarget.emit({ tabId, sourceTabId: 2 }),
    ];
    for (const report of creationFirst ? reports : reports.reverse()) {
      report();
      await turn();
      assert.equal(events.popupTasks.size, 0);
      assert.equal(events.popupSources.size, 0);
      assert.deepEqual([...f.tabs.extensionCreated], [tabId]);
    }
    f.chrome.tabData.delete(tabId);
    f.chrome.tabs.onRemoved.emit(tabId, { windowId: 3, isWindowClosing: false });
    assert.equal(f.tabs.extensionCreated.size, 0);
  }
});

test("the id of an opened tab is forgotten when Chrome replaces it or closes it before confirming it", async () => {
  const f = await setup();
  listen(f);
  const opened = await f.run({ version: 2, action: "open_tab" });
  const { tabId } = await f.tabs.resolve(opened.tab);
  assert.equal(f.tabs.extensionCreated.size, 1);
  f.chrome.replaceTab(tabId, 70);
  await turn();
  assert.equal(f.tabs.extensionCreated.size, 0);
  assert.equal((await f.tabs.resolve(opened.tab)).tabId, 70);

  const create = f.chrome.tabs.create;
  f.chrome.tabs.create = async options => {
    const tab = await create(options);
    f.chrome.tabData.delete(tab.id);
    f.chrome.tabs.onRemoved.emit(tab.id, { windowId: 3, isWindowClosing: false });
    return tab;
  };
  await assert.rejects(f.run({ version: 2, action: "open_tab" }));
  await turn();
  assert.equal(f.tabs.extensionCreated.size, 0);
});

// Runs an agent click on the claimed tab 2 and calls `whilePressed` while
// Chrome handles the press, which is when a page script's pop-up appears.
async function agentClick(f, whilePressed) {
  const epoch = (await f.fresh()).interaction_epoch;
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (...args) => {
    if (args[1] === "Input.dispatchMouseEvent" && args[2].type === "mousePressed") whilePressed();
    return send(...args);
  };
  try { return await f.run(f.input(epoch)); }
  finally { f.chrome.debugger.sendCommand = send; }
}

test("script popup joins opener group and restores remembered ids with a disclosed activation", async () => {
  const f = await setup();
  const events = listen(f);
  f.chrome.allowPopupRecovery = true;
  f.chrome.tabData.set(30, { id: 30, groupId: -1, windowId: 99, active: true });
  const reply = await agentClick(f, () => {
    f.chrome.tabs.onCreated.emit({ id: 30, openerTabId: 2, windowId: 99, active: true });
    f.chrome.tabs.onActivated.emit({ tabId: 30, windowId: 99 });
    f.chrome.webNavigation.onCreatedNavigationTarget.emit({ tabId: 30, sourceTabId: 2 });
  });
  await turn();
  await Promise.all(events.popupTasks.values());
  assert.equal(f.chrome.tabData.get(30).groupId, 7);
  assert.equal(f.agent.claims.get(30), f.agent.claims.get(2));
  assert.deepEqual(f.chrome.calls.find(call => call[0] === "restoreTab"), ["restoreTab", 1, { active: true }]);
  assert.deepEqual(f.chrome.calls.find(call => call[0] === "restoreWindow"), ["restoreWindow", 3, { focused: true }]);
  // The activation was seen during the click, so the click's own reply discloses it.
  assert.equal(reply.popup_activated_briefly, true);
  assert.equal((await f.fresh()).popup_activated_briefly, undefined);
  assert.equal(f.chrome.calls.some(call => call[0] === "get" && call[1] === 1), false);
});

test("a popup grouped only after its opener's route said goodbye gets no claim and no focus change", async () => {
  const f = await setup();
  const events = listen(f);
  f.chrome.allowPopupRecovery = true;
  f.chrome.tabData.set(30, { id: 30, groupId: -1, windowId: 99, active: true });
  const group = f.chrome.tabs.group;
  const grouping = deferred();
  const released = deferred();
  f.chrome.tabs.group = async options => {
    if (options.tabIds.includes(30)) {
      grouping.resolve();
      await released.promise;
    }
    return group(options);
  };
  await agentClick(f, () => {
    f.chrome.tabs.onCreated.emit({ id: 30, openerTabId: 2, windowId: 99, active: true });
    f.chrome.tabs.onActivated.emit({ tabId: 30, windowId: 99 });
  });
  await grouping.promise;
  await f.agent.goodbye(route);
  assert.equal(f.agent.claims.has(2), false);
  released.resolve();
  await Promise.all(events.popupTasks.values());
  assert.equal(f.agent.claims.has(30), false, "the ended route's claim came back on its popup");
  assert.equal(f.chrome.calls.some(call => call[0] === "restoreTab" || call[0] === "restoreWindow"), false);
});

test("popup activation before creation retains the preceding focus ids", async () => {
  const f = await setup();
  const events = listen(f);
  f.chrome.allowPopupRecovery = true;
  f.chrome.tabData.set(31, { id: 31, groupId: -1, windowId: 100, active: true });
  await agentClick(f, () => {
    f.chrome.tabs.onActivated.emit({ tabId: 31, windowId: 100 });
    f.chrome.windows.onFocusChanged.emit(100);
    f.chrome.tabs.onCreated.emit({ id: 31, openerTabId: 2, windowId: 100, active: true });
  });
  await turn();
  await Promise.all(events.popupTasks.values());
  assert.deepEqual(f.chrome.calls.find(call => call[0] === "restoreTab"), ["restoreTab", 1, { active: true }]);
  assert.deepEqual(f.chrome.calls.find(call => call[0] === "restoreWindow"), ["restoreWindow", 3, { focused: true }]);
});

test("a tab the person opens from a claimed tab joins Chrome's group unclaimed", async () => {
  const f = await setup();
  const events = listen(f);
  // The person clicks a link on the claimed tab while no agent action runs.
  // Chrome opens it beside its opener and puts it in the opener's group.
  f.chrome.tabData.set(32, { id: 32, groupId: 7, windowId: 3, active: true });
  f.chrome.tabs.onCreated.emit({ id: 32, openerTabId: 2, windowId: 3, active: true, groupId: 7 });
  f.chrome.webNavigation.onCreatedNavigationTarget.emit({ tabId: 32, sourceTabId: 2 });
  f.chrome.tabs.onActivated.emit({ tabId: 32, windowId: 3 });
  f.chrome.tabs.onUpdated.emit(32, { groupId: 7 }, { ...f.chrome.tabData.get(32) });
  await turn();
  await Promise.all(events.popupTasks.values());
  await turn();
  assert.equal(f.agent.claims.has(32), false);
  assert.equal(f.tabs.tabs.get(32)?.kind, "handed");
  assert.equal(f.chrome.calls.some(call => call[0] === "restoreTab" || call[0] === "restoreWindow"), false);
  const status = await f.run({ version: 2, action: "status" });
  assert.deepEqual(status.tabs.map(tab => [tab.tab === f.record.handle, tab.claimed, tab.handed]), [[true, true, true], [false, false, true]]);
  // Opening it was the person's input, not a pop-up from the agent's click.
  assert.equal((await f.fresh()).popup_activated_briefly, undefined);
});

test("a window the person opens from a claimed tab is never grouped or claimed", async () => {
  const f = await setup();
  const events = listen(f);
  f.chrome.tabData.set(33, { id: 33, groupId: -1, windowId: 101, active: true });
  f.chrome.calls.length = 0;
  f.chrome.tabs.onCreated.emit({ id: 33, openerTabId: 2, windowId: 101, active: true });
  f.chrome.webNavigation.onCreatedNavigationTarget.emit({ tabId: 33, sourceTabId: 2 });
  await turn();
  await Promise.all(events.popupTasks.values());
  assert.equal(f.agent.claims.has(33), false);
  assert.equal(f.tabs.tabs.has(33), false);
  assert.equal(f.chrome.tabData.get(33).groupId, -1);
  assert.deepEqual(f.chrome.calls, []);
});

test("a tab opened from a claimed tab after an agent click ends is not claimed", async () => {
  const f = await setup();
  const events = listen(f);
  await agentClick(f, () => {});
  f.chrome.tabData.set(34, { id: 34, groupId: -1, windowId: 3, active: false });
  f.chrome.tabs.onCreated.emit({ id: 34, openerTabId: 2, windowId: 3, active: false });
  await turn();
  await Promise.all(events.popupTasks.values());
  assert.equal(f.agent.claims.has(34), false);
  assert.equal(f.tabs.tabs.has(34), false);
});

test("popup from an outside opener is not listed read grouped or driven", async () => {
  const f = await setup();
  listen(f);
  f.chrome.calls.length = 0;
  f.chrome.tabs.onCreated.emit({ id: 40, openerTabId: 1, active: true, windowId: 3 });
  f.chrome.webNavigation.onCreatedNavigationTarget.emit({ tabId: 40, sourceTabId: 1 });
  await turn();
  assert.equal(f.chrome.calls.length, 0);
  assert.equal(f.tabs.tabs.has(40), false);
});

test("focus never counts as interaction but unattributed navigation still invalidates", async () => {
  const f = await setup();
  listen(f);
  f.chrome.tabs.onActivated.emit({ tabId: 2, windowId: 3 });
  f.chrome.windows.onFocusChanged.emit(3);
  assert.equal(f.epochs.record(2).epoch, 0);
  f.chrome.webNavigation.onBeforeNavigate.emit({ tabId: 2, frameId: 0 });
  assert.equal(f.epochs.record(2).epoch, 1);
  await f.fresh();
  const epoch = f.epochs.record(2).epoch;
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (...args) => {
    if (args[1] === "Page.navigate") {
      f.chrome.webNavigation.onBeforeNavigate.emit({ tabId: 2, frameId: 0 });
      f.chrome.webNavigation.onCommitted.emit({ tabId: 2, frameId: 0 });
    }
    return send(...args);
  };
  await f.run({ ...f.cdp([{ method: "Page.navigate", params: { url: "http://localhost/" } }]), interaction_epoch: epoch });
  assert.equal(f.epochs.record(2).epoch, epoch);
});

test("manual group removal cancels pending actions and removes sentinel coverage", async () => {
  const f = await setup();
  listen(f);
  f.chrome.tabData.get(2).groupId = -1;
  f.chrome.tabs.onUpdated.emit(2, { groupId: -1 });
  await turn();
  assert.equal(f.tabs.tabs.has(2), false);
  assert.equal(f.agent.claims.has(2), false);
  assert.ok(f.chrome.calls.some(call => call[0] === "sentinel" && call[2].operation === "disable"));
});

test("toolbar and context menu hand over and take back only the named tab", async () => {
  const chrome = fakeChrome();
  const worker = start(chrome);
  await turn();
  chrome.action.onClicked.emit(chrome.tabData.get(2));
  await turn();
  assert.equal(chrome.tabData.get(2).groupId, worker.tabs.groups.latest().id);
  assert.equal(worker.tabs.tabs.has(1), false);
  chrome.contextMenus.onClicked.emit({ menuItemId: "agent-handover" }, chrome.tabData.get(2));
  await turn();
  assert.equal(chrome.tabData.get(2).groupId, -1);
  assert.equal(worker.tabs.tabs.has(2), false);
  worker.bridge.drop();
  await worker.bridge.disconnecting;
});

test("worker restart recovers only its recorded group and keeps its handles", async () => {
  const f = await setup();
  const { AgentTabs } = await import("../tabs.mjs");
  const restarted = new AgentTabs(f.chrome);
  await restarted.ready;
  const tabs = await restarted.list();
  assert.equal(tabs.length, 1);
  // An agent may hold the handle across the restart; it must keep naming the tab.
  assert.equal(tabs[0].tab, f.record.handle);
  assert.equal(restarted.tabs.has(1), false);
  assert.ok(f.chrome.calls.some(call => call[0] === "query" && call[1].groupId === 7));
});

test("handover failures are visible on the toolbar in plain words and log no page detail", async t => {
  const chrome = fakeChrome();
  const worker = start(chrome);
  await turn();
  const logged = { info: [], error: [] };
  for (const level of ["info", "error"]) t.mock.method(console, level, (...line) => logged[level].push(line.join(" ")));
  const unknown = "This tab couldn't be handed over. Reload the page and try again.";
  for (const [error, level, title] of [
    [new Error("Cannot access a chrome:// URL"), "info", "This page can't be handed over. Chrome keeps its own pages private."],
    [new Error("Tabs cannot be edited right now (user may be dragging a tab)."), "info", "Chrome can't hand over a tab while a tab is being dragged. Let go of it and try again."],
    [new Refusal("tab_not_in_agent_group"), "info", "This tab left the Fonso group before it was handed over. Try again."],
    [new Refusal("extension_error"), "error", "This tab couldn't be handed over. Reload the Alfonso extension on Chrome's extensions page and try again."],
    [new Refusal("a_reason_added_later"), "error", unknown],
    [new Error('Cannot access contents of url "https://private.example/letter". PRIVATE TITLE'), "error", unknown],
  ]) {
    worker.tabs.toggle = async () => { throw error; };
    for (const source of ["toolbar", "menu"]) {
      chrome.calls.length = logged.info.length = logged.error.length = 0;
      if (source === "toolbar") chrome.action.onClicked.emit(chrome.tabData.get(2));
      else chrome.contextMenus.onClicked.emit({ menuItemId: "agent-handover" }, chrome.tabData.get(2));
      await turn();
      assert.deepEqual(chrome.calls.find(call => call[0] === "badge"), ["badge", { tabId: 2, text: "!" }]);
      assert.deepEqual(chrome.calls.find(call => call[0] === "title"), ["title", { tabId: 2, title }]);
      assert.doesNotMatch(title, /[a-z]_[a-z]/, "a reason code reached the person");
      assert.equal(logged[level].length, 1, `${error.message}: ${JSON.stringify(logged)}`);
      assert.equal(logged[level === "info" ? "error" : "info"].length, 0);
      assert.doesNotMatch(logged[level][0], /private|https?:/i);
    }
  }
  worker.bridge.drop();
  await worker.bridge.disconnecting;
});

test("a failure that names no tab leaves the button of the other tabs alone", async t => {
  const chrome = fakeChrome();
  const worker = start(chrome);
  t.mock.method(console, "info", () => {});
  const errors = [];
  t.mock.method(console, "error", line => errors.push(line));
  await worker.tabs.join(2, "handed");
  worker.tabs.reconcile = async () => { throw new Error("query failed"); };
  chrome.calls.length = 0;
  chrome.tabGroups.onUpdated.emit({ ...chrome.groups.get(7) });
  await turn();
  assert.equal(errors.length, 1);
  assert.equal(chrome.calls.some(call => ["badge", "title"].includes(call[0])), false);
  worker.bridge.drop();
  await worker.bridge.disconnecting;
});

test("a tab in a person-made Agent group moves into our group without adopting its neighbors", async () => {
  const chrome = fakeChrome();
  chrome.groups.set(99, { id: 99, title: "Agent", windowId: 3 });
  for (const tab of chrome.tabData.values()) tab.groupId = 99;
  const worker = start(chrome);
  await turn();
  chrome.action.onClicked.emit(chrome.tabData.get(2));
  await turn();
  assert.notEqual(worker.tabs.groups.latest().id, 99);
  assert.equal(chrome.tabData.get(2).groupId, worker.tabs.groups.latest().id);
  assert.equal(chrome.tabData.get(1).groupId, 99);
  assert.equal(worker.tabs.tabs.has(1), false);
  assert.equal(worker.tabs.tabs.get(2).kind, "handed");
  assert.ok(chrome.calls.some(call => call[0] === "badge" && call[1].text === ""));
  worker.bridge.drop();
  await worker.bridge.disconnecting;
});

test("dragging into the recorded group hands over a background tab and moving out withdraws it", async () => {
  const f = await setup();
  listen(f);
  f.chrome.tabData.set(3, { id: 3, windowId: 3, groupId: f.tabs.groups.latest().id, active: false });
  f.chrome.tabs.onUpdated.emit(3, { groupId: f.tabs.groups.latest().id });
  await turn();
  const record = f.tabs.tabs.get(3);
  assert.equal(record.kind, "handed");
  assert.ok(f.chrome.calls.some(call => call[0] === "inject" && call[1].target.tabId === 3));
  assert.ok((await f.tabs.list()).some(tab => tab.tab === record.handle));
  assert.equal(f.chrome.tabData.get(3).active, false);
  f.chrome.tabs.onUpdated.emit(3, { title: "ignored" });
  await turn();
  assert.equal(f.tabs.tabs.get(3).handle, record.handle);
  f.chrome.tabData.get(3).groupId = -1;
  f.chrome.tabs.onUpdated.emit(3, { groupId: -1 });
  await turn();
  assert.equal(f.tabs.tabs.has(3), false);
  assert.equal(f.chrome.calls.some(call => ["restoreTab", "restoreWindow"].includes(call[0])), false);
});

test("a delayed group event cannot adopt an outside tab or a namesake group", async () => {
  const f = await setup();
  listen(f);
  f.chrome.tabs.onUpdated.emit(1, { groupId: f.tabs.groups.latest().id });
  await turn();
  assert.equal(f.tabs.tabs.has(1), false);
  f.chrome.groups.set(99, { id: 99, title: "Agent", windowId: 3 });
  f.chrome.tabData.get(1).groupId = 99;
  f.chrome.tabs.onUpdated.emit(1, { groupId: 99 });
  await turn();
  assert.equal(f.tabs.tabs.has(1), false);
});

test("status adopts a grouped active tab without a groupId event and logs only membership metadata", async t => {
  const f = await setup();
  const logs = [];
  t.mock.method(console, "info", line => logs.push(line));
  f.chrome.tabData.get(1).url = "https://private.invalid/do-not-log";
  f.chrome.tabData.get(1).title = "PRIVATE_TITLE";
  f.chrome.calls.length = 0;
  await f.chrome.tabs.group({ groupId: f.tabs.groups.latest().id, tabIds: [1] });
  assert.equal(f.tabs.tabs.has(1), false, "group API must not invent an onUpdated groupId delta");
  const status = await f.run({ version: 2, action: "status" });
  const record = f.tabs.tabs.get(1);
  assert.equal(record.kind, "handed");
  assert.ok(status.tabs.some(tab => tab.tab === record.handle && tab.handed && !tab.claimed));
  assert.equal(f.chrome.calls.filter(call => call[0] === "inject" && call[1].target.tabId === 1).length, 1);
  assert.ok(logs.some(line => line.includes("source=status tab=1 group=7 decision=adopted_handed")));
  assert.ok(logs.every(line => !line.includes("private.invalid") && !line.includes("PRIVATE_TITLE")));
  assert.ok(f.chrome.calls.filter(call => call[0] === "query").every(call => call[1].groupId === 7 && call[1].windowId === 3));
  const again = await f.run({ version: 2, action: "status" });
  assert.ok(again.tabs.some(tab => tab.tab === record.handle));
  assert.equal(f.chrome.tabData.get(1).active, true);
  assert.equal(f.chrome.tabData.get(2).active, false);
  assert.equal(f.chrome.calls.some(call => ["restoreTab", "restoreWindow"].includes(call[0])), false);
});

test("a full-tab update adopts a background group member when changeInfo has no groupId", async () => {
  const f = await setup();
  listen(f);
  f.chrome.tabData.set(3, { id: 3, windowId: 3, groupId: -1, active: false });
  await f.chrome.tabs.group({ groupId: f.tabs.groups.latest().id, tabIds: [3] });
  f.chrome.tabs.onUpdated.emit(3, { status: "complete" }, { ...f.chrome.tabData.get(3) });
  await turn();
  assert.equal(f.tabs.tabs.get(3).kind, "handed");
  assert.ok(f.chrome.calls.some(call => call[0] === "inject" && call[1].target.tabId === 3));
  f.chrome.tabData.get(3).groupId = -1;
  f.chrome.tabs.onUpdated.emit(3, { status: "complete" }, { ...f.chrome.tabData.get(3) });
  await turn();
  assert.equal(f.tabs.tabs.has(3), false);
  assert.equal(f.chrome.tabData.get(3).active, false);
});

test("move and group-property hints reconcile only the recorded group without reclassifying owned tabs", async () => {
  const f = await setup();
  listen(f);
  const original = f.tabs.tabs.get(2);
  f.chrome.calls.length = 0;
  f.chrome.tabs.onMoved.emit(1, { windowId: 3, fromIndex: 0, toIndex: 1 });
  f.chrome.tabGroups.onUpdated.emit({ id: 7, windowId: 3, collapsed: true });
  await turn();
  assert.deepEqual([...f.tabs.tabs.keys()], [2]);
  assert.equal(f.tabs.tabs.get(2), original);
  assert.equal(f.chrome.calls.some(call => call[0] === "get" && call[1] === 1), false);
  f.chrome.tabData.set(3, { id: 3, windowId: 3, groupId: -1, active: false });
  await f.chrome.tabs.group({ groupId: 7, tabIds: [3] });
  f.chrome.tabs.onMoved.emit(3, { windowId: 3, fromIndex: 2, toIndex: 1 });
  await turn();
  assert.equal(f.tabs.tabs.get(3).kind, "handed");
  assert.ok(f.chrome.calls.filter(call => call[0] === "query").every(call => call[1].groupId === 7));
});

for (const [source, emit] of [
  ["tabs.onRemoved", (chrome, old) => chrome.tabs.onRemoved.emit(old, { windowId: 3, isWindowClosing: false })],
  ["tabs.onReplaced", (chrome, old) => chrome.tabs.onReplaced.emit(4, old)],
  ["webNavigation.onTabReplaced", (chrome, old) => chrome.webNavigation.onTabReplaced.emit({ tabId: 4, replacedTabId: old })],
  ["tabs.onUpdated (departure)", (chrome, old) => chrome.tabs.onUpdated.emit(old, { groupId: -1 }, { id: old, windowId: 3, groupId: -1 })],
  ["tabs.onReplaced (added id)", (chrome, added) => chrome.tabs.onReplaced.emit(added, 4)],
]) {
  test(`${source} invalidates custody for an unrecorded live group member`, async () => {
    const f = await setup();
    listen(f);
    f.chrome.tabData.set(3, { id: 3, windowId: 3, groupId: f.tabs.groups.latest().id });
    f.chrome.tabData.set(4, { id: 4, windowId: 3, groupId: -1 });
    await f.agent.popupNavigationRules.inventory(2, () => f.tabs.groups.ids());
    assert.equal(f.tabs.tabs.has(3), false);
    f.chrome.tabData.delete(3);

    const { membershipHintGeneration, custodyGeneration } = f.tabs;
    emit(f.chrome, 1);
    assert.equal(f.tabs.membershipHintGeneration, membershipHintGeneration, "unrelated tabs do not invalidate");
    emit(f.chrome, 3);
    assert.equal(f.tabs.membershipHintGeneration, membershipHintGeneration + 1);
    assert.equal(f.tabs.custodyGeneration, custodyGeneration + 1);
    await turn();
    assert.deepEqual([...f.tabs.tabs.keys()], [2], "a hint does not hand over a tab");
  });
}

test("tabGroups.onCreated in the Agent window invalidates custody without adopting the group", async () => {
  const f = await setup();
  listen(f);
  const { membershipHintGeneration, custodyGeneration } = f.tabs;
  const group = f.tabs.groups.latest();
  f.chrome.tabGroups.onCreated.emit({ id: 8, windowId: 5 });
  assert.equal(f.tabs.membershipHintGeneration, membershipHintGeneration, "an unrelated window does not invalidate");
  f.chrome.tabGroups.onCreated.emit({ id: 9, windowId: group.windowId });
  assert.equal(f.tabs.membershipHintGeneration, membershipHintGeneration + 1);
  assert.equal(f.tabs.custodyGeneration, custodyGeneration + 1);
  assert.equal(f.tabs.groups.latest(), group);
  assert.deepEqual([...f.tabs.tabs.keys()], [2]);
});

test("windows.onRemoved and early tabs.onCreated hint only for the Agent window", async () => {
  const f = await setup();
  listen(f);
  const { membershipHintGeneration, custodyGeneration } = f.tabs;
  const group = f.tabs.groups.latest();
  const windowId = group.windowId;
  f.chrome.windows.onRemoved.emit(windowId + 1);
  f.chrome.tabs.onCreated.emit({ id: 21, windowId: windowId + 1, groupId: -1 });
  f.chrome.tabs.onCreated.emit({ id: 22, windowId, groupId: group.id + 1 });
  assert.equal(f.tabs.membershipHintGeneration, membershipHintGeneration);
  f.chrome.windows.onRemoved.emit(windowId);
  assert.equal(f.tabs.membershipHintGeneration, membershipHintGeneration + 1);
  f.chrome.tabs.onCreated.emit({ id: 23, windowId, groupId: -1 });
  f.chrome.tabs.onCreated.emit({ id: 24, windowId });
  assert.equal(f.tabs.membershipHintGeneration, membershipHintGeneration + 3);
  assert.equal(f.tabs.custodyGeneration, custodyGeneration + 3);
  assert.equal(f.tabs.groups.latest(), group);
  assert.deepEqual([...f.tabs.tabs.keys()], [2]);
});

test("tabGroups remove/create during a cross-window move invalidates and keeps custody", async () => {
  const f = await setup();
  listen(f);
  const { membershipHintGeneration, custodyGeneration } = f.tabs;
  const group = f.tabs.groups.latest();
  f.chrome.moveGroup(group.id, 4);
  // Both events invalidate the last membership check before anything is asked.
  assert.ok(f.tabs.membershipHintGeneration >= membershipHintGeneration + 2);
  assert.ok(f.tabs.custodyGeneration >= custodyGeneration + 2);
  await turn();
  assert.equal(f.tabs.groups.latest(), group);
  assert.equal(group.windowId, 4);
  assert.equal(f.tabs.tabs.get(2), f.record);
  assert.equal(f.agent.claims.size, 1);
});

test("a removed group is forgotten and a later group with its id is not trusted", async () => {
  const f = await setup();
  listen(f);
  const group = f.tabs.groups.latest();
  f.chrome.tabData.get(2).groupId = -1;
  f.chrome.removeGroup(group.id);
  await turn();
  assert.equal(f.tabs.groups.latest(), null);
  assert.equal(f.tabs.tabs.size, 0);
  assert.equal(f.agent.claims.size, 0);
  f.chrome.groups.set(group.id, { id: group.id, windowId: 3 });
  f.chrome.tabGroups.onCreated.emit({ id: group.id, windowId: 3 });
  await turn();
  assert.equal(f.tabs.groups.latest(), null);
});

test("status reconciliation cannot adopt a tab while our own join is pending", async () => {
  const f = await setup();
  f.chrome.tabData.set(3, { id: 3, windowId: 3, groupId: -1, active: false });
  const gate = deferred();
  const group = f.chrome.tabs.group;
  f.chrome.tabs.group = async options => { const id = await group(options); await gate.promise; return id; };
  const joining = f.tabs.join(3, "opened");
  await turn();
  await f.tabs.list();
  assert.equal(f.tabs.tabs.has(3), false);
  gate.resolve();
  const record = await joining;
  assert.equal(record.kind, "opened");
  assert.equal(f.tabs.tabs.get(3), record);
});

test("status cannot re-adopt a handed tab while take-back waits for ungroup", async () => {
  const f = await setup();
  const gate = deferred();
  const ungroup = f.chrome.tabs.ungroup;
  f.chrome.tabs.ungroup = async id => { await gate.promise; return ungroup(id); };
  const takingBack = f.tabs.toggle(2);
  await turn();
  assert.equal((await f.tabs.list()).length, 0);
  gate.resolve();
  await takingBack;
  assert.equal(f.tabs.tabs.has(2), false);
  assert.equal(f.chrome.tabData.get(2).groupId, -1);
});

test("concurrent update hints and status install a new member observer once", async () => {
  const f = await setup();
  listen(f);
  f.chrome.tabData.set(3, { id: 3, windowId: 3, groupId: 7, active: false });
  f.chrome.tabs.onUpdated.emit(3, { status: "complete" }, { ...f.chrome.tabData.get(3) });
  f.chrome.tabs.onMoved.emit(3, { windowId: 3, fromIndex: 2, toIndex: 1 });
  const status = await f.run({ version: 2, action: "status" });
  await turn();
  assert.equal(f.chrome.calls.filter(call => call[0] === "inject" && call[1].target.tabId === 3).length, 1);
  const record = f.tabs.tabs.get(3);
  assert.ok(status.tabs.some(tab => tab.tab === record.handle && tab.handed));
});

test("a restored worker discovers later group members even without membership events", async () => {
  const f = await setup();
  const { AgentTabs } = await import("../tabs.mjs");
  const adopted = [];
  const restarted = new AgentTabs(f.chrome, () => {}, async id => { adopted.push(id); });
  await restarted.ready;
  f.chrome.tabData.set(3, { id: 3, windowId: 3, groupId: -1, active: false });
  await f.chrome.tabs.group({ groupId: 7, tabIds: [3] });
  const status = await restarted.list();
  assert.equal(restarted.tabs.get(3).kind, "handed");
  assert.ok(status.some(tab => tab.tab === restarted.tabs.get(3).handle));
  assert.deepEqual(adopted, [3]);
});

test("recorded groupId update then move then status exposes the handed handle to its route", async () => {
  const f = await setup();
  listen(f);
  const order = [];
  f.chrome.tabs.onUpdated.addListener(id => { if (id === 1) order.push("onUpdated"); });
  f.chrome.tabs.onMoved.addListener(id => { if (id === 1) order.push("onMoved"); });
  await f.chrome.tabs.group({ groupId: 7, tabIds: [1] });
  f.chrome.tabs.onUpdated.emit(1, { groupId: 7 }, { ...f.chrome.tabData.get(1) });
  f.chrome.tabs.onMoved.emit(1, { fromIndex: 0, toIndex: 1, windowId: 3 });
  order.push("status");
  const status = await f.run({ version: 2, action: "status" });
  assert.deepEqual(order, ["onUpdated", "onMoved", "status"]);
  const record = f.tabs.tabs.get(1);
  assert.equal(record.kind, "handed");
  assert.equal(f.agent.claims.has(1), false);
  assert.deepEqual(status.tabs.find(tab => tab.tab === record.handle), {
    tab: record.handle, claimed: false, handed: true, interaction_epoch: 0,
  });
  assert.notEqual(record.handle, "1");
  assert.equal(f.chrome.calls.filter(call => call[0] === "inject" && call[1].target.tabId === 1).length, 1);
  assert.equal(f.chrome.tabData.get(1).groupId, 7);
  assert.equal(f.chrome.tabData.get(1).windowId, 3);
  const claimed = await f.run({ version: 2, action: "claim_tab", tab: record.handle });
  assert.equal(claimed.tab, record.handle);
  const own = await f.run({ version: 2, action: "status" });
  assert.equal(own.tabs.find(tab => tab.tab === record.handle).claimed, true);
  const other = await f.run({ version: 2, action: "status" }, { channel: 9, epoch: 1 });
  assert.equal(other.tabs.some(tab => tab.tab === record.handle), false);
  assert.equal(f.chrome.tabData.get(1).active, true);
});
