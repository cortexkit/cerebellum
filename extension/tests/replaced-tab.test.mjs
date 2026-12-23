import assert from "node:assert/strict";
import { test } from "node:test";
import { AgentTabs } from "../tabs.mjs";
import { BrowserEvents } from "../events.mjs";
import { deferred } from "./fake-chrome.mjs";
import { read, route, setup, turn } from "./harness.mjs";

const other = { channel: 9, epoch: 4 };
const settle = async () => { for (let i = 0; i < 5; i += 1) await turn(); };

// One claimed tab the person handed over (id 2) and one the agent opened.
async function twoTabs() {
  const f = await setup();
  f.failures = [];
  new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent, (id, error) => f.failures.push([id, error.reason])).listen();
  const opened = await f.run({ version: 2, action: "open_tab", url: "https://example.com/" });
  f.opened = { handle: opened.tab, id: (await f.tabs.resolve(opened.tab)).tabId };
  f.handed = { handle: f.record.handle, id: 2 };
  f.readTab = tab => f.run({ version: 2, action: "cdp", tab, commands: [read] });
  f.status = async owner => (await f.run({ version: 2, action: "status" }, owner)).tabs;
  return f;
}

for (const kind of ["handed", "opened"]) {
  test(`a replaced ${kind} tab keeps its handle, kind and claim, and its next read starts fresh`, async () => {
    const f = await twoTabs();
    const { handle, id } = f[kind];
    const before = await f.readTab(handle);
    f.chrome.replaceTab(id, 40);
    await settle();
    assert.equal(f.tabs.tabs.has(id), false);
    assert.deepEqual([f.tabs.tabs.get(40).handle, f.tabs.tabs.get(40).kind], [handle, kind]);
    const listed = (await f.status()).find(row => row.tab === handle);
    assert.deepEqual([listed.claimed, listed.handed], [true, kind === "handed"]);
    assert.equal((await f.status()).length, 2);
    // Input saved with the old page's read is refused, and sends nothing.
    f.chrome.calls.length = 0;
    await assert.rejects(f.run({ version: 2, action: "cdp", tab: handle, interaction_epoch: before.interaction_epoch,
      observer_continuity: before.observer_continuity, commands: [{ method: "Page.navigate", params: { url: "https://example.com/next" } }] }));
    assert.equal(f.chrome.calls.some(call => call[0] === "cdp" && call[2] === "Page.navigate"), false);
    const after = await f.readTab(handle);
    assert.equal(after.observer_available, true);
    assert.notEqual(after.interaction_epoch, before.interaction_epoch);
    await assert.rejects(f.run({ version: 2, action: "cdp", tab: handle, commands: [read] }, other), { reason: "tab_not_claimed" });
    assert.deepEqual(f.failures, []);
  });

  test(`a ${kind} tab replaced outside its group, or gone, is withdrawn`, async () => {
    for (const gone of [false, true]) {
      const f = await twoTabs();
      const { handle, id } = f[kind];
      f.chrome.replaceTab(id, 40, { groupId: -1, before: () => { if (gone) f.chrome.tabData.delete(40); } });
      await settle();
      assert.equal(f.tabs.tabs.has(40), false);
      assert.equal(f.agent.claims.has(40), false);
      await assert.rejects(f.readTab(handle), { reason: "unknown_tab" });
    }
  });
}

test("no action uses the new id before Chrome has said where the tab is", async () => {
  const f = await twoTabs();
  const answer = deferred();
  const get = f.chrome.tabs.get;
  f.chrome.tabs.get = async id => { if (id === 40) await answer.promise; return get(id); };
  f.chrome.replaceTab(f.handed.id, 40, { groupId: -1 });
  const reading = f.readTab(f.handed.handle);
  await settle();
  assert.equal(f.chrome.calls.some(call => call[0] === "attach" && call[1].tabId === 40), false);
  answer.resolve();
  await assert.rejects(reading, { reason: "tab_not_in_agent_group" });
  assert.equal(f.chrome.calls.some(call => call[0] === "attach" && call[1].tabId === 40), false);
});

test("an opened tab stays opened when Chrome reports the new id's group first", async () => {
  for (const adopted of [false, true]) {
    const f = await twoTabs();
    const { handle, id } = f.opened;
    const report = tab => f.chrome.tabs.onUpdated.emit(40, { groupId: tab.groupId }, tab);
    if (adopted) {
      // The new id has been adopted as a handed tab before the event arrives.
      const listeners = [...f.chrome.tabs.onReplaced.listeners];
      f.chrome.tabs.onReplaced.listeners.clear();
      f.chrome.replaceTab(id, 40, { before: report });
      await settle();
      assert.equal(f.tabs.tabs.get(40).kind, "handed");
      for (const listener of listeners) listener(40, id);
    } else f.chrome.replaceTab(id, 40, { before: report });
    await settle();
    assert.deepEqual([f.tabs.tabs.get(40).handle, f.tabs.tabs.get(40).kind], [handle, "opened"]);
    assert.equal((await f.readTab(handle)).tab, handle);
    assert.deepEqual(f.failures, [], "a replaced tab never shows a failed handover");
  }
});

test("a new id another route has claimed stays with that route", async () => {
  const f = await twoTabs();
  const { handle, id } = f.opened;
  f.chrome.tabData.set(40, { ...f.chrome.tabData.get(id), id: 40 });
  f.chrome.tabs.onUpdated.emit(40, { groupId: 7 }, f.chrome.tabData.get(40));
  await settle();
  const theirs = f.tabs.tabs.get(40).handle;
  await f.run({ version: 2, action: "claim_tab", tab: theirs }, other);
  f.chrome.tabData.delete(id);
  f.chrome.tabs.onReplaced.emit(40, id);
  await settle();
  assert.equal(f.tabs.tabs.get(40).handle, theirs);
  assert.equal(f.agent.claims.get(40), "9:4");
  await assert.rejects(f.readTab(handle), { reason: "unknown_tab" });
});

test("two replacements in a row end at the last id", async () => {
  for (const between of [async () => {}, settle]) {
    const f = await twoTabs();
    f.chrome.replaceTab(f.opened.id, 40);
    await between();
    f.chrome.replaceTab(40, 41);
    await settle();
    assert.deepEqual([...f.tabs.tabs.keys()], [2, 41]);
    assert.deepEqual([f.tabs.tabs.get(41).handle, f.tabs.tabs.get(41).kind], [f.opened.handle, "opened"]);
    assert.deepEqual([...f.agent.claims.keys()], [2, 41]);
    assert.equal((await f.readTab(f.opened.handle)).tab, f.opened.handle);
  }
});

test("a replacement during a click or present ends the action as a tab that goes away does", async () => {
  for (const action of ["click", "present"]) {
    const outcomes = [];
    for (const replaced of [false, true]) {
      const f = await twoTabs();
      const { epoch } = await f.fresh().then(reply => ({ epoch: reply.interaction_epoch }));
      const interrupt = () => {
        if (replaced) f.chrome.replaceTab(2, 40);
        else { f.chrome.tabData.delete(2); f.chrome.tabs.onRemoved.emit(2, {}); }
      };
      if (action === "click") {
        const send = f.chrome.debugger.sendCommand;
        f.chrome.debugger.sendCommand = async (target, method, params) => {
          const reply = await send(target, method, params);
          if (params?.type === "mousePressed") interrupt();
          return reply;
        };
      } else {
        f.chrome.tabs.update = async () => { interrupt(); return {}; };
        f.chrome.windows.update = async () => ({});
      }
      const plan = action === "click" ? f.input(epoch) : { version: 2, action: "present", tab: f.handed.handle };
      outcomes.push(await f.run(plan).then(() => "done", error => error.reason));
      await settle();
      if (replaced) assert.equal((await f.readTab(f.handed.handle)).tab, f.handed.handle);
    }
    assert.notEqual(outcomes[1], "done");
    assert.equal(outcomes[1], outcomes[0], action);
  }
});

test("a route that ends while Chrome replaces its tabs still loses every claim", async () => {
  for (const end of [f => f.agent.goodbye(route), f => f.agent.release("2:1")]) {
    const f = await twoTabs();
    const ungroup = f.chrome.tabs.ungroup;
    f.chrome.tabs.ungroup = async id => {
      f.chrome.tabs.ungroup = ungroup;
      if (id === 2) f.chrome.replaceTab(f.opened.id, 40);
      else { f.chrome.replaceTab(id, 40); throw new Error(`No tab with id: ${id}.`); }
      return ungroup(id);
    };
    await end(f);
    await settle();
    assert.equal(f.agent.claims.size, 0);
    assert.equal(f.tabs.tabs.has(40), false, "the opened tab left its group");
    assert.equal(f.chrome.tabData.get(40).groupId, -1);
    await assert.rejects(f.readTab(f.opened.handle), { reason: "unknown_tab" });
  }
});

test("a restarted worker keeps a replaced tab, but adopts one replaced while it was down", async () => {
  const f = await twoTabs();
  f.chrome.replaceTab(f.opened.id, 40);
  await settle();
  const again = new AgentTabs(f.chrome);
  await again.ready;
  assert.deepEqual([again.tabs.get(40).handle, again.tabs.get(40).kind], [f.opened.handle, "opened"]);
  // No worker hears this event, and the stored record names only the old id.
  f.chrome.tabs.onReplaced.listeners.clear();
  f.chrome.replaceTab(40, 41);
  const later = new AgentTabs(f.chrome);
  await later.ready;
  assert.equal(later.tabs.get(41).kind, "handed");
  assert.notEqual(later.tabs.get(41).handle, f.opened.handle);
});

// How a read loads a discarded tab: from its history, or by a reload where that
// does nothing or can't be trusted to load this tab's page.
const HISTORY = [["Page.navigateToHistoryEntry", 8]];
for (const [name, { id = 40, prepare, loads }] of Object.entries({
  "from its history": { loads: () => HISTORY },
  "by a reload if it kept its id": { id: 2, loads: id => [["reload", id]] },
  "by a reload if the history loads nothing": {
    prepare: f => {
      const tab = f.chrome.tabData.get(40), frames = f.chrome.webNavigation.getAllFrames;
      delete tab.frameless;
      f.chrome.webNavigation.getAllFrames = async query => tab.discarded ? [] : frames(query);
    },
    loads: id => [...HISTORY, ["reload", id]],
  },
  "by a reload if Chrome refuses its history": {
    prepare: f => { f.chrome.debugger.fail = method => method === "Page.getNavigationHistory"; }, loads: id => [["reload", id]],
  },
  "by a reload if its history names another page": {
    prepare: f => { f.chrome.debugger.answer = { currentIndex: 0, entries: [{ id: 8, url: "https://other.example/" }] }; }, loads: id => [["reload", id]],
  },
})) {
  test(`a read loads a discarded tab ${name}, in the background, and input never does`, async () => {
    const f = await twoTabs();
    f.chrome.tabData.get(2).url = "https://example.com/";
    const saved = await f.fresh();
    f.chrome.discardTab(2, id);
    await settle();
    const send = f.chrome.debugger.sendCommand;
    const readAt = [];
    f.chrome.debugger.sendCommand = async (target, method, params) => {
      if (method === read.method) readAt.push(f.chrome.tabData.get(target.tabId).status);
      const reply = await send(target, method, params);
      if (f.chrome.debugger.fail?.(method)) throw new Error("refused");
      return method === "Page.getNavigationHistory" ? f.chrome.debugger.answer ?? reply : reply;
    };
    prepare?.(f);
    f.chrome.calls.length = 0;
    const loaded = () => f.chrome.calls.flatMap(([call, target, method, params]) => call === "reload" ? [[call, target]]
      : method === "Page.navigateToHistoryEntry" ? [[method, params.entryId]] : []);
    const refusesSavedInput = reason => assert.rejects(f.run({ ...f.input(saved.interaction_epoch), observer_continuity: saved.observer_continuity }), { reason });
    await refusesSavedInput("observer_unavailable");
    assert.deepEqual(loaded(), []);
    assert.equal(f.chrome.tabData.get(id).discarded, true);
    assert.equal((await f.readTab(f.handed.handle)).observer_available, true);
    assert.deepEqual(loaded(), loads(id));
    assert.deepEqual(readAt, ["complete"], "the read waited for the page");
    await f.readTab(f.handed.handle);
    assert.deepEqual(loaded(), loads(id), "a loaded page is not loaded again");
    await refusesSavedInput("fresh_read_required");
    assert.equal(f.chrome.calls.some(call => call[0] === "cdp" && call[2].startsWith("Input.")), false);
    const attachments = name => f.chrome.calls.filter(call => call[0] === name).length;
    assert.equal(attachments("detach"), attachments("attach"));
    assert.deepEqual(f.failures, []);
  });
}

test("a discarded tab the person takes back while its history is read is neither loaded nor read", async () => {
  const f = await twoTabs();
  f.chrome.tabData.get(2).url = "https://example.com/";
  f.chrome.discardTab(2, 40);
  await settle();
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    const reply = await send(target, method, params);
    if (method === "Page.getNavigationHistory") f.chrome.tabData.get(40).groupId = -1;
    return reply;
  };
  f.chrome.calls.length = 0;
  await assert.rejects(f.readTab(f.handed.handle), { reason: "tab_not_in_agent_group" });
  await settle();
  assert.deepEqual(f.chrome.calls.filter(call => call[0] === "reload" || call[0] === "cdp").map(call => call[2]), ["Page.getNavigationHistory"]);
  assert.equal(f.chrome.calls.filter(call => call[0] === "detach").length, 1);
});
