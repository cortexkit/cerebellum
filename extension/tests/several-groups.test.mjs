import assert from "node:assert/strict";
import { test } from "node:test";
import { AgentTabs } from "../tabs.mjs";
import { AgentTabs as SingleGroupTabs } from "./tabs-revision-38.mjs";
import { BrowserEvents } from "../events.mjs";
import { start } from "../service-worker.mjs";
import { deferred, fakeChrome } from "./fake-chrome.mjs";
import { guardPolicy, press, read, release, route, setup, turn } from "./harness.mjs";

const other = { channel: 9, epoch: 1 };
const settle = async () => { for (let i = 0; i < 5; i++) await turn(); };
const windowOf = (chrome, id) => chrome.tabData.get(id).windowId;
const groupOf = (chrome, id) => chrome.tabData.get(id).groupId;

// Tabs 1 and 2 are in window 3, tabs 41 and 42 in window 4.
function twoWindows(chrome = fakeChrome()) {
  for (const id of [41, 42]) chrome.tabData.set(id, { id, windowId: 4, groupId: -1, active: id === 41 });
  return chrome;
}

async function worker(t, chrome = twoWindows()) {
  t.mock.method(console, "info", () => {});
  const worker = start(chrome);
  await worker.tabs.ready;
  t.after(async () => { worker.bridge.drop(); await worker.bridge.disconnecting; });
  const click = async id => { chrome.action.onClicked.emit({ ...chrome.tabData.get(id) }); await settle(); };
  return { ...worker, chrome, click };
}

// Tab 2 in window 3 is handed over and claimed by `route`; window 4 has no group yet.
async function claimed(t) {
  t.mock.method(console, "info", () => {});
  const f = await setup();
  twoWindows(f.chrome);
  new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent).listen();
  t.after(() => f.agent.popupNavigationRules.active?.close());
  const claim = (tab, owner) => f.run({ version: 2, action: "claim_tab", tab }, owner);
  const open = (plan = {}, owner) => f.run({ version: 2, action: "open_tab", ...plan }, owner).then(async reply => (await f.tabs.resolve(reply.tab)).tabId);
  const status = async owner => (await f.run({ version: 2, action: "status" }, owner)).tabs;
  return { ...f, claim, open, status };
}

test("handing over a tab in a second window makes a group there and moves no tab", async t => {
  const f = await worker(t);
  await f.click(2);
  await f.click(41);
  assert.equal(windowOf(f.chrome, 2), 3);
  assert.equal(windowOf(f.chrome, 41), 4);
  assert.notEqual(groupOf(f.chrome, 41), -1);
  assert.notEqual(groupOf(f.chrome, 41), groupOf(f.chrome, 2));
  assert.deepEqual([...f.tabs.tabs.keys()], [2, 41]);
  assert.equal(f.chrome.calls.some(call => call[0] === "badge" && call[1].text === "!"), false);
  assert.equal(f.chrome.groups.get(groupOf(f.chrome, 41)).title, "Fonso");
  // A second tab of either window joins the group its window has.
  await f.click(42);
  await f.click(1);
  assert.equal(groupOf(f.chrome, 42), groupOf(f.chrome, 41));
  assert.equal(groupOf(f.chrome, 1), groupOf(f.chrome, 2));
  assert.equal(f.chrome.groups.size, 2);
});

test("a tab moved from one Agent group to another keeps its handle and claim, whatever event comes first", async t => {
  const f = await claimed(t);
  await f.tabs.join(41, "handed");
  const target = groupOf(f.chrome, 41);
  const epoch = f.chrome.sentinels.get("2:0");
  f.chrome.regroup(2, target);
  await settle();
  assert.equal(f.tabs.tabs.get(2), f.record);
  assert.equal(f.agent.claims.get(2), "2:1");
  assert.equal(f.chrome.sentinels.get("2:0"), epoch, "the observer was not replaced");
  assert.deepEqual((await f.status()).find(tab => tab.tab === f.record.handle)?.claimed, true);
  await f.fresh();
  const stored = (await f.chrome.storage.local.get("agentGroupRecord")).agentGroupRecord.groups;
  assert.deepEqual(stored.find(group => group.id === target).members.sort(), [2, 41]);
});

test("the first group a window gets is made once for two handovers at the same time", async () => {
  const chrome = twoWindows();
  const tabs = new AgentTabs(chrome);
  await Promise.all([tabs.join(41, "handed"), tabs.join(42, "handed")]);
  assert.equal(chrome.groups.size, 1);
  assert.equal(groupOf(chrome, 41), groupOf(chrome, 42));
});

for (const title of ["Fonso", "Agent"]) test(`a group a person named ${title} gets no tab and makes no tab available`, async t => {
  const f = await worker(t);
  f.chrome.groups.set(99, { id: 99, windowId: 4, title, color: "blue" });
  f.chrome.tabData.get(42).groupId = 99;
  await f.click(2);
  await f.click(41);
  assert.notEqual(groupOf(f.chrome, 41), 99);
  assert.equal(f.chrome.groups.get(99).title, title);
  assert.deepEqual(await f.tabs.list().then(tabs => tabs.map(tab => tab.tabId)), [2, 41]);
});

test("a window that can't have groups refuses and leaves the tab where it is", async t => {
  const f = await worker(t);
  f.chrome.groupless.add(4);
  await f.click(41);
  assert.equal(windowOf(f.chrome, 41), 4);
  assert.equal(f.tabs.tabs.has(41), false);
  assert.match(f.chrome.calls.findLast(call => call[0] === "title")[1].title, /^This window can't have a Fonso group\./);
});

test("a tab dragged out of every Agent group is withdrawn, and landing in another one is a new handover", async t => {
  const f = await claimed(t);
  await f.tabs.join(41, "handed");
  const tab = f.chrome.tabData.get(2);
  // Chrome keeps a tab the person drags to another window in no group until
  // it is dropped. The lookup finds it there.
  Object.assign(tab, { groupId: -1, windowId: 50 });
  f.chrome.tabs.onUpdated.emit(2, { groupId: -1 }, { ...tab });
  await settle();
  assert.equal(f.tabs.tabs.has(2), false);
  assert.equal(f.agent.claims.has(2), false);
  await assert.rejects(f.fresh(), { reason: "unknown_tab" });
  Object.assign(tab, { groupId: groupOf(f.chrome, 41), windowId: 4 });
  f.chrome.tabs.onUpdated.emit(2, { groupId: tab.groupId }, { ...tab });
  await settle();
  assert.equal(f.tabs.tabs.get(2).kind, "handed");
  assert.notEqual(f.tabs.tabs.get(2).handle, f.record.handle);
  assert.equal(f.agent.claims.has(2), false);
});

test("an answer older than the person's move cannot authorize an action", async t => {
  const f = await claimed(t);
  const get = f.chrome.tabs.get;
  const asked = deferred();
  const answer = deferred();
  f.chrome.tabs.get = async id => {
    f.chrome.tabs.get = get;
    const tab = await get(id); // Still in the group.
    asked.resolve();
    await answer.promise;
    return tab;
  };
  const checking = assert.rejects(f.tabs.eligible(2), { reason: "tab_not_in_agent_group" });
  await asked.promise;
  f.chrome.tabData.get(2).groupId = -1;
  f.chrome.tabs.onUpdated.emit(2, { groupId: -1 }, { ...f.chrome.tabData.get(2) });
  answer.resolve();
  await checking;
});

test("no input is sent to a tab that left its group during the plan", async t => {
  const f = await claimed(t);
  await f.tabs.join(41, "handed");
  const epoch = (await f.fresh()).interaction_epoch;
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    if (method === read.method) {
      const tab = f.chrome.tabData.get(2);
      tab.groupId = -1;
      f.chrome.tabs.onUpdated.emit(2, { groupId: -1 }, { ...tab });
    }
    return send(target, method, params);
  };
  f.chrome.calls.length = 0;
  await assert.rejects(f.run({ ...f.cdp([read, press, release]), interaction_epoch: epoch }), { reason: "cancelled" });
  assert.equal(f.chrome.calls.some(call => call[0] === "cdp" && call[2] === press.method), false);
});

test("a group moved to another window keeps its tabs, and its window id follows", async t => {
  const f = await claimed(t);
  f.chrome.moveGroup(7, 4);
  await settle();
  assert.equal(f.tabs.tabs.get(2), f.record);
  assert.equal(f.agent.claims.get(2), "2:1");
  assert.equal(f.tabs.groups.get(7).windowId, 4);
  assert.equal(f.chrome.localStore.agentGroupRecord.groups[0].windowId, 4);
  await f.fresh();
  // The window the group left has none now, and the window it is in has one.
  await f.tabs.join(1, "handed");
  assert.notEqual(groupOf(f.chrome, 1), 7);
  await f.tabs.join(41, "handed");
  assert.equal(groupOf(f.chrome, 41), 7);
});

test("a group moved without any event is followed at the next check", async t => {
  const f = await claimed(t);
  f.chrome.groups.get(7).windowId = f.chrome.tabData.get(2).windowId = 4;
  await f.fresh();
  assert.equal(f.tabs.groups.get(7).windowId, 4);
});

test("of two groups in one window the button uses the one the person touched last", async t => {
  const f = await claimed(t);
  await f.tabs.join(41, "handed");
  const second = groupOf(f.chrome, 41);
  f.chrome.moveGroup(7, 4);
  await settle();
  assert.equal(f.tabs.groups.size, 2, "both groups stay");
  await f.tabs.join(42, "handed");
  assert.equal(groupOf(f.chrome, 42), 7, "the person moved this one last");
  await f.tabs.toggle(42);
  f.chrome.tabGroups.onUpdated.emit({ ...f.chrome.groups.get(second), collapsed: true });
  // An agent working in the other group doesn't change the person's choice.
  await f.fresh();
  await f.tabs.join(42, "handed");
  assert.equal(groupOf(f.chrome, 42), second);
});

test("open_tab with an opener opens in the opener's group", async t => {
  const f = await claimed(t);
  const { handle } = await f.tabs.join(41, "handed");
  await f.claim(handle);
  const opened = await f.open({ url: "http://localhost/", opener_tab: f.record.handle });
  assert.equal(groupOf(f.chrome, opened), 7);
  assert.equal(windowOf(f.chrome, opened), 3);
});

test("open_tab without an opener opens beside the tab its session used last", async t => {
  const f = await claimed(t);
  const { handle } = await f.tabs.join(41, "handed");
  await f.claim(handle, other);
  const second = groupOf(f.chrome, 41);
  assert.equal(groupOf(f.chrome, await f.open({}, route)), 7, "another session's later use counts for nothing");
  assert.equal(groupOf(f.chrome, await f.open({}, other)), second);
  // A session that used no tab yet gets the group used last by anyone.
  assert.equal(groupOf(f.chrome, await f.open({}, { channel: 10, epoch: 1 })), second);
  await f.fresh();
  assert.equal(groupOf(f.chrome, await f.open({}, { channel: 11, epoch: 1 })), 7);
  assert.equal(f.chrome.groups.size, 2, "no window got a second group");
});

for (const step of ["create", "group"]) for (const stop of ["cancel", "goodbye", "disconnect"]) {
  test(`a tab that arrives after ${stop} ended its call during tabs.${step} leaves the group and stays open`, async t => {
    const f = await claimed(t);
    const original = f.chrome.tabs[step];
    const asked = deferred(), answer = deferred();
    f.chrome.tabs[step] = async options => {
      asked.resolve();
      await answer.promise;
      return original(options);
    };
    const state = await f.agent.prepare(route, { version: 2, action: "open_tab" }, f.agent.connectionEpoch);
    const ended = assert.rejects(f.agent.execute(state), { reason: "cancelled" });
    await asked.promise;
    if (stop === "cancel") await f.agent.cancel(state);
    else if (stop === "goodbye") await f.agent.goodbye(route);
    else await f.agent.disconnect();
    answer.resolve();
    await ended;
    await settle();
    // The fake Chrome's first new tab is 10. It refuses to close any tab.
    assert.equal(groupOf(f.chrome, 10), -1);
    assert.equal(f.tabs.tabs.has(10), false);
    assert.equal(f.agent.claims.has(10), false);
    assert.equal(groupOf(f.chrome, 2), 7, "the person's tab stays handed over");
  });
}

test("open_tab falls back when its session's last tab was taken back, and works with no group at all", async t => {
  const f = await claimed(t);
  await f.tabs.join(41, "handed");
  await f.tabs.toggle(2);
  assert.equal(groupOf(f.chrome, await f.open()), 7, "the group the person used last");
  const empty = twoWindows();
  const tabs = new AgentTabs(empty);
  const opened = await tabs.open();
  assert.equal(empty.calls.find(call => call[0] === "create")[1].windowId, undefined, "Chrome picks the window");
  assert.equal(groupOf(empty, opened.tabId), tabs.groups.latest().id);
});

test("an emptied group is forgotten and the others stay", async t => {
  const f = await claimed(t);
  await f.tabs.join(41, "handed");
  f.chrome.tabData.get(2).groupId = -1;
  f.chrome.removeGroup(7);
  await settle();
  assert.equal(f.tabs.tabs.has(2), false);
  assert.equal(f.tabs.tabs.has(41), true);
  assert.deepEqual(f.tabs.groups.ids(), [groupOf(f.chrome, 41)]);
  assert.deepEqual(f.chrome.localStore.agentGroupRecord.groups.map(group => group.id), f.tabs.groups.ids());
});

test("moving the last tab of one group into another keeps that tab although its group ended", async t => {
  const f = await claimed(t);
  await f.tabs.join(41, "handed");
  f.chrome.regroup(2, groupOf(f.chrome, 41));
  f.chrome.removeGroup(7);
  await settle();
  assert.equal(f.tabs.tabs.get(2), f.record);
  assert.equal(f.agent.claims.get(2), "2:1");
  assert.equal(f.tabs.groups.size, 1);
});

test("status finds tabs dragged into any recorded group and asks about no other", async t => {
  const f = await claimed(t);
  await f.tabs.join(41, "handed");
  f.chrome.tabData.get(1).groupId = 7;
  f.chrome.tabData.get(42).groupId = groupOf(f.chrome, 41);
  f.chrome.groups.set(99, { id: 99, windowId: 5, title: "Agent", color: "blue" });
  f.chrome.tabData.set(51, { id: 51, windowId: 5, groupId: 99, active: false });
  f.chrome.calls.length = 0;
  assert.equal((await f.status()).length, 4);
  assert.deepEqual([...f.tabs.tabs.keys()].sort((a, b) => a - b), [1, 2, 41, 42]);
  const asked = f.chrome.calls.filter(call => call[0] === "query").map(call => call[1].groupId);
  assert.deepEqual([...new Set(asked)].sort(), f.tabs.groups.ids().sort());
  assert.equal(f.chrome.calls.some(call => call[0] === "get" && call[1] === 51), false);
});

test("releasing a session's tabs ungroups them in every window and no others", async t => {
  const f = await claimed(t);
  await f.claim((await f.tabs.join(41, "handed")).handle);
  await f.claim((await f.tabs.join(42, "handed")).handle, other);
  await f.run({ version: 2, action: "close" });
  assert.equal(groupOf(f.chrome, 2), -1);
  assert.equal(groupOf(f.chrome, 41), -1);
  assert.notEqual(groupOf(f.chrome, 42), -1);
  assert.deepEqual([...f.tabs.tabs.keys()], [42]);
});

test("close and the end of a session take the tabs a Fonso opened out of the group, and close does so with the handed ones", async t => {
  for (const [end, handedStays] of [["close", false], ["goodbye", true]]) {
    const f = await claimed(t);
    const opened = await f.open({ url: "http://localhost/" });
    const elsewhere = await f.open({}, other);
    assert.equal(groupOf(f.chrome, opened), 7);
    // Chrome's event about the ungrouped tab arrives before its answer.
    const ungroup = f.chrome.tabs.ungroup;
    f.chrome.tabs.ungroup = async id => {
      await ungroup(id);
      f.chrome.tabs.onUpdated.emit(id, { groupId: -1 }, { ...f.chrome.tabData.get(id) });
    };
    const touched = f.tabs.groups.get(7).touched;
    if (end === "close") await f.run({ version: 2, action: "close" });
    else await f.agent.goodbye(route);
    await settle();
    assert.equal(groupOf(f.chrome, opened), -1, end);
    assert.equal(f.tabs.tabs.has(opened), false);
    assert.equal(groupOf(f.chrome, 2), handedStays ? 7 : -1, end);
    assert.equal(f.tabs.tabs.get(2), handedStays ? f.record : undefined);
    assert.equal(groupOf(f.chrome, elsewhere), 7, "another session's tab stays");
    assert.ok(f.chrome.tabData.has(opened), "no tab is closed");
    if (handedStays) assert.equal(f.tabs.groups.get(7).touched, touched, "the person touched nothing");
    assert.equal((await f.status()).length, handedStays ? 1 : 0);
  }
});

test("an opened tab Chrome won't ungroup is never offered as a handed one", async t => {
  const f = await claimed(t);
  const { tab: handle } = await f.run({ version: 2, action: "open_tab" });
  const { tabId } = await f.tabs.resolve(handle);
  f.chrome.tabs.ungroup = async () => { throw new Error("Tabs cannot be edited right now (user may be dragging a tab)."); };
  await f.agent.goodbye(route);
  assert.equal(groupOf(f.chrome, tabId), 7);
  assert.equal(f.tabs.tabs.get(tabId).kind, "opened");
  assert.deepEqual((await f.status()).map(tab => tab.tab), [f.record.handle]);
  await assert.rejects(f.tabs.resolve(handle), { reason: "unknown_tab" });
});

test("returning one tab from the second window leaves the first alone", async t => {
  const f = await claimed(t);
  const { handle } = await f.tabs.join(41, "handed");
  await f.claim(handle);
  await f.run({ version: 2, action: "release_tab", tab: handle });
  assert.equal(groupOf(f.chrome, 41), -1);
  assert.equal(groupOf(f.chrome, 2), 7);
  assert.equal(f.tabs.tabs.has(2), true);
});

test("a pop-up joins its opener's group, not the one used last", async t => {
  const f = await claimed(t);
  await f.tabs.join(41, "handed");
  f.chrome.allowPopupRecovery = true;
  f.chrome.tabData.set(60, { id: 60, windowId: 99, groupId: -1, active: false });
  await f.tabs.adoptPopup(60, 2);
  assert.equal(groupOf(f.chrome, 60), 7);
  assert.equal(windowOf(f.chrome, 60), 3);
});

test("tabs of every Agent group are covered by an action's pop-up rules", async t => {
  const f = await claimed(t);
  await f.tabs.join(41, "handed");
  const epoch = (await f.fresh()).interaction_epoch;
  await f.run({ ...f.input(epoch), navigation_guard: guardPolicy() });
  const [block] = await f.chrome.declarativeNetRequest.getSessionRules();
  assert.deepEqual(block.condition.excludedTabIds, [1, 42]);
});

test("a second Agent group made during an action invalidates its tab exemptions", async t => {
  const f = await claimed(t);
  const epoch = (await f.fresh()).interaction_epoch;
  await f.run({ ...f.input(epoch), navigation_guard: guardPolicy() });
  const scope = f.agent.popupNavigationRules.active;
  assert.equal(await scope.groupIsCurrent(), true);
  await f.tabs.join(41, "handed");
  assert.equal(await scope.groupIsCurrent(), false);
});

test("a restarted worker keeps every group, handle and moved window", async t => {
  const f = await claimed(t);
  const second = await f.tabs.join(41, "handed");
  // Moved while no worker ran, so no event told anyone.
  f.chrome.groups.get(7).windowId = f.chrome.tabData.get(2).windowId = 4;
  const restarted = new AgentTabs(f.chrome);
  await restarted.ready;
  assert.deepEqual([...restarted.tabs].map(([id, tab]) => [id, tab.handle]).sort(), [[2, f.record.handle], [41, second.handle]]);
  assert.equal(restarted.groups.get(7).windowId, 4);
  assert.equal(restarted.groups.size, 2);
});

test("a restarted worker opens a tab in the group an agent used last", async t => {
  const f = await claimed(t);
  await f.tabs.join(41, "handed");
  let writes = 0;
  const set = f.chrome.storage.session.set;
  f.chrome.storage.session.set = async value => { if ("agentGroup" in value) writes += 1; return set(value); };
  await f.fresh();
  await settle();
  assert.equal(writes, 1);
  await f.fresh();
  await settle();
  assert.equal(writes, 1, "a further use of the same group changes nothing");
  const restarted = new AgentTabs(f.chrome);
  await restarted.ready;
  assert.equal(groupOf(f.chrome, (await restarted.open()).tabId), 7);
  // Which group the person touched last, and so where the toolbar button puts a tab, is unchanged.
  assert.deepEqual([...restarted.groups].map(({ touched }) => touched), [...f.tabs.groups].map(({ touched }) => touched));
});

test("after a reload each group is judged on its own", async t => {
  const f = await claimed(t);
  await f.tabs.join(41, "handed");
  f.chrome.groups.get(7).title = "Work";
  f.chrome.clearSession();
  const reloaded = new AgentTabs(f.chrome);
  await reloaded.ready;
  assert.deepEqual([...reloaded.tabs.keys()], [41]);
  assert.deepEqual(f.chrome.localStore.agentGroupRecord.groups.map(group => group.id), [groupOf(f.chrome, 41)]);
  // A browser start drops what was re-adopted, not a group made since.
  await reloaded.join(1, "handed");
  await reloaded.startedBrowser();
  assert.deepEqual([...reloaded.tabs.keys()], [1]);
  assert.deepEqual(f.chrome.localStore.agentGroupRecord.groups.map(group => group.members), [[1]]);
});

test("the record of the version with one group is read after an update", async () => {
  for (const reloaded of [true, false]) {
    const chrome = twoWindows();
    const before = new SingleGroupTabs(chrome);
    const { handle } = await before.join(2, "handed");
    assert.deepEqual(chrome.localStore.agentGroupRecord, { id: 7, windowId: 3, members: [2] });
    // Chrome clears storage.session on an update; without that it is a restart.
    if (reloaded) chrome.clearSession();
    const after = new AgentTabs(chrome);
    await after.ready;
    assert.deepEqual([...after.tabs.keys()], [2]);
    assert.equal(after.tabs.get(2).handle === handle, !reloaded);
    assert.equal(chrome.groups.get(7).title, "Fonso");
    assert.equal(groupOf(chrome, 2), 7);
    await after.join(41, "handed");
    assert.equal(after.groups.size, 2);
    assert.equal(chrome.localStore.agentGroupRecord.id, undefined);
  }
});

test("an old group Chrome won't rename now is adopted and renamed at the next start", async () => {
  const chrome = twoWindows();
  await new SingleGroupTabs(chrome).join(2, "handed");
  chrome.clearSession();
  const update = chrome.tabGroups.update;
  chrome.tabGroups.update = async () => { throw new Error("Tabs cannot be edited right now (user may be dragging a tab)."); };
  const first = new AgentTabs(chrome);
  await first.ready;
  assert.deepEqual([...first.tabs.keys()], [2]);
  assert.equal(chrome.groups.get(7).title, "Agent");
  chrome.tabGroups.update = update;
  const second = new AgentTabs(chrome);
  await second.ready;
  assert.equal(second.tabs.get(2).handle, first.tabs.get(2).handle);
  assert.equal(chrome.groups.get(7).title, "Fonso");
});

test("the version with one group adopts nothing from the new record and deletes it", async () => {
  for (const reloaded of [true, false]) {
    const chrome = twoWindows();
    const newer = new AgentTabs(chrome);
    await newer.join(2, "handed");
    await newer.join(41, "handed");
    if (reloaded) chrome.clearSession();
    chrome.calls.length = 0;
    const older = new SingleGroupTabs(chrome);
    await older.ready;
    assert.equal(older.group, null);
    assert.deepEqual(await older.list(), []);
    assert.deepEqual(chrome.calls.filter(call => ["group", "ungroup", "groupUpdate", "query"].includes(call[0])), []);
    if (reloaded) assert.equal(chrome.localStore.agentGroupRecord, undefined, "a later update can't adopt from it either");
    // The person hands the tab over again.
    await older.join(2, "handed");
    assert.deepEqual([...older.tabs.keys()], [2]);
  }
});

test("a damaged or unknown record adopts nothing", async () => {
  for (const record of [{ version: 3, groups: [{ id: 7, windowId: 3, members: [2] }] }, { version: 2 }, { version: 2, groups: [null, {}, { id: "7", windowId: 3 }] }, 7, []]) {
    const chrome = twoWindows();
    chrome.groups.set(7, { id: 7, windowId: 3, title: "Agent", color: "blue" });
    chrome.tabData.get(2).groupId = 7;
    chrome.localStore.agentGroupRecord = record;
    const tabs = new AgentTabs(chrome);
    await tabs.ready;
    assert.equal(tabs.groups.size, 0);
    assert.equal(chrome.localStore.agentGroupRecord, undefined);
  }
});
