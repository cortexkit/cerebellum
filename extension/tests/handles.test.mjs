import assert from "node:assert/strict";
import { test } from "node:test";
import { AgentTabs } from "../tabs.mjs";
import { ServiceContract } from "../contract.mjs";
import { fakeChrome } from "./fake-chrome.mjs";
import { read, route, setup } from "./harness.mjs";

const SHORT = /^t-[a-z2-7]{8}$/;
const ALPHABET = "abcdefghijklmnopqrstuvwxyz234567";
// A fresh fake Chrome has counted no load before, so its first load is 0,
// written `aa`; the next is 1, written `ab`.
const FIRST = "t-aa";
const SECOND = "t-ab";

// The random bytes that mint `handle`'s last six characters, for scripting a draw.
const bytesOf = handle => Array.from(handle.slice(-6), char => ALPHABET.indexOf(char));

// Each draw takes the next scripted handle's random characters.
function script(tabs, ...handles) {
  tabs.randomBytes = bytes => {
    assert.ok(handles.length, "an unscripted draw");
    bytes.set(bytesOf(handles.shift()));
    return bytes;
  };
}

// An extension reload, update or browser start: Chrome clears storage.session
// and starts a new worker, while storage.local, the tabs and the group stay.
async function reloadExtension(chrome) {
  chrome.clearSession();
  const tabs = new AgentTabs(chrome);
  await tabs.ready;
  return tabs;
}

// A worker restart within one load: storage.session stays.
async function restartWorker(chrome) {
  const tabs = new AgentTabs(chrome);
  // The restore draws only after reading storage, so scripting no draws here
  // is in time; an unexpected draw fails the test.
  script(tabs);
  await tabs.ready;
  return tabs;
}

test("tab handles are t-, two characters naming the load and six random base32 characters", async () => {
  const f = await setup();
  assert.match(f.record.handle, SHORT);
  assert.ok(f.record.handle.startsWith(FIRST));
  const opened = await f.tabs.open();
  assert.match(opened.handle, SHORT);
  assert.deepEqual((await f.tabs.list()).map(tab => SHORT.test(tab.tab) && tab.tab.startsWith(FIRST)), [true, true]);
});

test("a draw equal to a current tab's handle is drawn again", async () => {
  const f = await setup();
  script(f.tabs, f.record.handle, `${FIRST}abcdef`);
  const joined = await f.tabs.join(1, "handed");
  assert.equal(joined.handle, `${FIRST}abcdef`);
});

test("a re-minted handle never repeats one a tab held before", async () => {
  const f = await setup();
  script(f.tabs, `${FIRST}aaaaaa`);
  // An agent-opened tab is claimed by the route that opened it.
  const open = await f.agent.prepare(route, { version: 2, action: "open_tab" }, 50);
  const opened = await f.agent.execute(open);
  await f.agent.finish(open);
  assert.equal(opened.tab, `${FIRST}aaaaaa`);
  const tabId = [...f.tabs.tabs].find(([, record]) => record.handle === opened.tab)[0];
  // Closing the route takes the opened tab out of its group. When Chrome
  // refuses that, the tab keeps its group and gets a new handle. The first draw
  // repeats its retired handle and the second the handed tab's current one.
  const ungroup = f.chrome.tabs.ungroup;
  f.chrome.tabs.ungroup = async id => { if (id === tabId) throw new Error("synthetic rejection"); return ungroup(id); };
  script(f.tabs, `${FIRST}aaaaaa`, f.record.handle, `${FIRST}bbbbbb`);
  await f.agent.release(`${route.channel}:${route.epoch}`);
  assert.equal(f.tabs.tabs.get(tabId).handle, `${FIRST}bbbbbb`);
  // A later tab cannot take the retired handle either.
  script(f.tabs, `${FIRST}aaaaaa`, `${FIRST}cccccc`);
  assert.equal((await f.tabs.join(1, "handed")).handle, `${FIRST}cccccc`);
});

test("a restarted worker keeps its tabs' handles and the load prefix", async () => {
  const f = await setup();
  script(f.tabs, `${FIRST}openop`);
  const opened = await f.tabs.open();
  const restarted = await restartWorker(f.chrome);
  assert.deepEqual([...restarted.tabs].map(([id, record]) => [id, record.handle, record.kind]),
    [[2, f.record.handle, "handed"], [opened.tabId, `${FIRST}openop`, "opened"]]);
  assert.equal(f.chrome.localStore.agentHandleLoads, 0, "a worker restart is not a new load");
  // A second restart keeps them too: the first restart minted nothing.
  const again = await restartWorker(f.chrome);
  assert.deepEqual([...again.tabs].map(([, record]) => record.handle), [f.record.handle, `${FIRST}openop`]);
  // A tab joining after the restart takes the same load prefix.
  again.randomBytes = bytes => crypto.getRandomValues(bytes);
  assert.ok((await again.join(1, "handed")).handle.startsWith(FIRST));
});

test("a restarted worker never mints a handle its predecessor issued", async () => {
  const f = await setup();
  script(f.tabs, `${FIRST}retire`);
  await f.tabs.join(1, "handed");
  // Taken back, so its handle is retired but may still be held by an agent.
  await f.tabs.toggle(1);
  const restarted = await restartWorker(f.chrome);
  script(restarted, `${FIRST}retire`, f.record.handle, `${FIRST}dddddd`);
  assert.equal((await restarted.join(1, "handed")).handle, `${FIRST}dddddd`);
});

test("a tab without a stored handle gets a new one when a worker restarts", async () => {
  const f = await setup();
  // A tab dragged into the group while no worker ran has no stored handle.
  f.chrome.tabData.set(30, { id: 30, windowId: 3, groupId: 7, active: false });
  const restarted = new AgentTabs(f.chrome);
  script(restarted, f.record.handle, `${FIRST}eeeeee`);
  await restarted.ready;
  assert.equal(restarted.tabs.get(2).handle, f.record.handle);
  assert.equal(restarted.tabs.get(30).handle, `${FIRST}eeeeee`);
  // It is stored, so the next restart keeps it.
  const again = await restartWorker(f.chrome);
  assert.equal(again.tabs.get(30).handle, `${FIRST}eeeeee`);
});

test("each extension load takes the next load number, and re-adopted tabs get handles under it", async () => {
  const f = await setup();
  assert.equal(f.chrome.localStore.agentHandleLoads, 0);
  const reloaded = await reloadExtension(f.chrome);
  assert.equal(f.chrome.localStore.agentHandleLoads, 1);
  // The re-adopted group's tab has a new handle under the new load's prefix.
  const handle = reloaded.tabs.get(2).handle;
  assert.match(handle, SHORT);
  assert.ok(handle.startsWith(SECOND), handle);
  // The new load's handles never repeat the old load's, even when the random
  // part is drawn the same.
  const next = await restartWorker(f.chrome);
  script(next, f.record.handle);
  assert.equal((await next.join(1, "handed")).handle, `${SECOND}${f.record.handle.slice(-6)}`);
  assert.equal(f.chrome.localStore.agentHandleLoads, 1, "the worker restart took no new number");
});

test("a load with no group still counts itself, and the count wraps after 1024 loads", async () => {
  const chrome = fakeChrome();
  await reloadExtension(chrome);
  assert.equal(chrome.localStore.agentHandleLoads, 0);
  await reloadExtension(chrome);
  assert.equal(chrome.localStore.agentHandleLoads, 1);
  chrome.localStore.agentHandleLoads = 1022;
  const last = await reloadExtension(chrome);
  assert.ok((await last.join(1, "handed")).handle.startsWith("t-77"));
  const wrapped = await reloadExtension(chrome);
  assert.equal(chrome.localStore.agentHandleLoads, 0);
  assert.ok(wrapped.tabs.get(1).handle.startsWith(FIRST));
});

test("the stored redraw set holds only the current load's handles", async () => {
  const f = await setup();
  // A handle of another load left in the session store is dropped, since the
  // prefix keeps it from ever colliding with this load's handles.
  f.chrome.storage.session.set({ agentHandles: ["t-zzaaaaaa", f.record.handle] });
  const restarted = await restartWorker(f.chrome);
  script(restarted, `${FIRST}ffffff`);
  await restarted.join(1, "handed");
  const stored = (await f.chrome.storage.session.get("agentHandles")).agentHandles;
  assert.deepEqual(stored, [f.record.handle, `${FIRST}ffffff`]);
});

const refusedForStorage = error => error.reason === "extension_error" && /could not record tab handles/.test(error.detail.remedy);

test("a handle whose record cannot be written is never handed out", async () => {
  const f = await setup();
  const set = f.chrome.storage.session.set;
  f.chrome.storage.session.set = async value => {
    if ("agentHandles" in value) throw new Error("QUOTA_BYTES quota exceeded");
    return set(value);
  };
  await assert.rejects(f.tabs.join(1, "handed"), refusedForStorage);
  assert.equal(f.chrome.tabData.get(1).groupId, -1, "the tab is not grouped");
  assert.equal(f.tabs.tabs.has(1), false);
  // The tab was created before its handle was needed. A service that knows the
  // field is told that it stays open.
  for (const contract of [42, 43]) {
    f.agent.contract = new ServiceContract();
    f.agent.contract.named(contract);
    const tabs = f.chrome.tabData.size;
    await assert.rejects(f.run({ version: 2, action: "open_tab" }), error => refusedForStorage(error)
      && error.detail.tab_left_open === (contract === 43 ? true : undefined));
    assert.equal(f.chrome.tabData.size, tabs + 1);
  }
  // A tab the person drags in is not adopted either, and status says why.
  f.chrome.tabData.set(30, { id: 30, windowId: 3, groupId: 7, active: false });
  await assert.rejects(f.run({ version: 2, action: "status" }), refusedForStorage);
  assert.equal(f.tabs.tabs.has(30), false);
  // Closing the route can neither ungroup this agent-opened tab nor rotate its
  // handle, so the tab leaves custody and its old handle names nothing.
  f.chrome.tabs.ungroup = async () => { throw new Error("synthetic rejection"); };
  f.record.kind = "opened";
  const old = f.record.handle;
  await f.run({ version: 2, action: "close" });
  assert.equal(f.tabs.tabs.has(2), false);
  await assert.rejects(f.tabs.resolve(old), { reason: "unknown_tab" });
  // Once storage works again, minting does too.
  f.chrome.storage.session.set = set;
  assert.match((await f.tabs.join(1, "handed")).handle, SHORT);
});

test("a load number that cannot be read, written or understood refuses every mint", async () => {
  const failures = {
    read: chrome => {
      const get = chrome.storage.local.get;
      chrome.storage.local.get = async key => {
        if (key === "agentHandleLoads") throw new Error("storage unavailable");
        return get(key);
      };
    },
    write: chrome => {
      const set = chrome.storage.local.set;
      chrome.storage.local.set = async value => {
        if ("agentHandleLoads" in value) throw new Error("QUOTA_BYTES quota exceeded");
        return set(value);
      };
    },
    unreadable: chrome => { chrome.localStore.agentHandleLoads = "seven"; },
    session: chrome => {
      const set = chrome.storage.session.set;
      chrome.storage.session.set = async value => {
        if ("agentHandleLoad" in value) throw new Error("QUOTA_BYTES quota exceeded");
        return set(value);
      };
    },
  };
  for (const [name, fail] of Object.entries(failures)) {
    const chrome = fakeChrome();
    const local = chrome.storage.local;
    const session = chrome.storage.session;
    chrome.storage.local = { ...local };
    chrome.storage.session = { ...session };
    fail(chrome);
    const tabs = new AgentTabs(chrome);
    await tabs.ready;
    await assert.rejects(tabs.join(1, "handed"), refusedForStorage, name);
    assert.equal(chrome.tabData.get(1).groupId, -1, name);
    // The next mint tries again rather than keeping the failure.
    chrome.storage.local = local;
    chrome.storage.session = session;
    if (name === "unreadable") delete chrome.localStore.agentHandleLoads;
    const handle = (await tabs.join(1, "handed")).handle;
    assert.match(handle, SHORT, name);
  }
});

test("a handle is found only by exact match", async () => {
  const f = await setup();
  const handle = f.record.handle;
  const nearMisses = [
    handle.toUpperCase(),
    `T-${handle.slice(2)}`,
    handle.slice(0, -1),
    handle.slice(0, 4),
    `${handle}a`,
    ` ${handle}`,
    `t-${handle.slice(-6)}`,
    "0f8fad5b-d9cb-469f-a165-70867728950e",
  ];
  for (const tab of nearMisses) {
    await assert.rejects(f.tabs.resolve(tab), { reason: "unknown_tab" }, tab);
    await assert.rejects(f.run({ version: 2, action: "claim_tab", tab }), { reason: "unknown_tab" }, tab);
    await assert.rejects(f.run({ ...f.cdp([read]), tab }), { reason: "unknown_tab" }, tab);
  }
  assert.equal((await f.tabs.resolve(handle)).tabId, 2);
});
