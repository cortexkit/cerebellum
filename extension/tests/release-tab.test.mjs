import assert from "node:assert/strict";
import { test } from "node:test";
import { start } from "../service-worker.mjs";
import { EXTENSION_REVISION } from "../revision.mjs";
import { deferred, fakeChrome } from "./fake-chrome.mjs";
import { read, route, turn } from "./harness.mjs";

const plan = (action, fields) => ({ version: 2, action, ...fields });
const foreign = { ...route, channel: route.channel + 1 };
const target = 2;
const connectionEpoch = 50;
const ungroupCalls = chrome => chrome.calls.filter(([name]) => name === "ungroup");
const isTerminal = body => ["refused", "completed", "cancelled"].includes(body.type);

async function fixture(t) {
  const chrome = fakeChrome();
  const { agent, bridge, tabs, epochs } = start(chrome);
  await turn();
  let port = chrome.ports.at(-1);
  let epoch = connectionEpoch;
  const accept = () => {
    port.onMessage.emit({ type: "host_accepted", protocol: 1, epoch });
    port.onMessage.emit({ type: "relay", message: { id: 0, epoch, body: { type: "contract", revision: EXTENSION_REVISION } } });
  };
  accept();
  t.after(async () => { if (bridge.port) bridge.drop(); await bridge.disconnecting; });
  let nextId = 0;
  const send = (id, body) => port.onMessage.emit({ type: "relay", message: { id, epoch, body } });
  const begin = (command, owner = route) => {
    const id = ++nextId;
    const wait = predicate => {
      const matches = ({ message }) => message.id === id && predicate(message.body);
      const existing = port.sent.find(matches);
      if (existing) return Promise.resolve(existing.message.body);
      const pending = deferred();
      const listener = frame => {
        if (!matches(frame)) return;
        port.onPost.removeListener(listener);
        pending.resolve(frame.message.body);
      };
      port.onPost.addListener(listener);
      return pending.promise;
    };
    send(id, { type: "attach", route: owner, command });
    return {
      wait,
      frames: () => port.sent.filter(frame => frame.message.id === id).map(frame => frame.message.body),
      dispatch: () => send(id, { type: "dispatch" }),
      cancel: () => send(id, { type: "cancel" }),
      terminal: () => wait(isTerminal),
    };
  };
  const invoke = async (command, owner) => {
    const call = begin(command, owner);
    const initial = await call.wait(body => body.type === "attached" || isTerminal(body));
    if (initial.type !== "attached") return initial;
    call.dispatch();
    return call.terminal();
  };
  const result = async (command, owner) => {
    const reply = await invoke(command, owner);
    assert.equal(reply.type, "completed");
    return reply.result;
  };
  const claim = (tab, owner) => result(plan("claim_tab", { tab }), owner);
  const record = await tabs.join(target, "handed");
  await claim(record.handle);
  const release = plan("release_tab", { tab: record.handle });
  const status = async owner => (await result(plan("status"), owner)).tabs;
  const observeGroup = (groupId, tabId = target) => {
    const tab = chrome.tabData.get(tabId);
    tab.groupId = groupId;
    chrome.tabs.onUpdated.emit(tabId, { groupId }, { ...tab });
  };
  const reconnect = async () => {
    await bridge.disconnecting;
    bridge.connect();
    port = chrome.ports.at(-1);
    epoch++;
    accept();
  };
  return { chrome, agent, bridge, tabs, epochs, record, release, begin, invoke, result, claim, status, observeGroup, reconnect };
}

function refusal(reply, reason) {
  assert.equal(reply.type, "refused");
  assert.equal(reply.input_dispatched, false);
  assert.equal(reply.detached, true);
  const body = JSON.parse(reply.reason);
  assert.equal(body.reason, reason);
  assert.equal(body.extension_revision, EXTENSION_REVISION);
  if (reason === "tab_release_unconfirmed") assert.match(body.remedy, /call status/);
  if (reason === "tab_release_refused") assert.equal("remedy" in body, false);
}

const attached = call => call.wait(body => body.type === "attached");
const checks = { timeout: 6000 };

test("release shape and target refusals never ungroup or grant custody", checks, async t => {
  const f = await fixture(t);
  const a = f.release;
  for (const invalid of [plan("release_tab"), { ...a, tab: false }, { ...a, tab: "" }, { ...a, url: "about:blank" }, { ...a, extra: true }]) {
    refusal(await f.invoke(invalid), "invalid_plan");
  }
  refusal(await f.invoke({ ...a, tab: "unknown" }), "unknown_tab");
  refusal(await f.invoke(a, foreign), "tab_claimed_by_other_route");
  assert.equal((await f.status(foreign)).length, 0);
  assert.equal((await f.status())[0].claimed, true);

  const handed = (await f.tabs.join(1, "handed")).handle;
  refusal(await f.invoke({ ...a, tab: handed }), "tab_not_claimed");
  assert.equal((await f.status()).find(tab => tab.tab === handed).claimed, false);

  const opened = (await f.result(plan("open_tab"))).tab;
  refusal(await f.invoke({ ...a, tab: opened }, foreign), "tab_claimed_by_other_route");
  refusal(await f.invoke({ ...a, tab: opened }), "tab_not_handed");
  assert.equal((await f.status()).find(tab => tab.tab === opened).claimed, true);

  f.chrome.tabData.get(target).groupId = -1; // No notification reaches the registry.
  refusal(await f.invoke(a, foreign), "tab_not_in_agent_group");
  assert.equal((await f.status()).some(tab => tab.tab === a.tab), false);
  assert.equal(f.agent.claims.has(target), false);
  assert.deepEqual(ungroupCalls(f.chrome), []);
});

for (const timing of ["before acknowledgement", "after acknowledgement"]) {
  test(`return one tab with withdrawal ${timing}`, checks, async t => {
    const f = await fixture(t);
    const { chrome, agent, tabs, epochs } = f;
    const group = tabs.groups.latest();
    const sibling = (await tabs.join(1, "handed")).handle;
    await f.claim(sibling);
    const otherId = 8;
    chrome.tabData.set(otherId, { id: otherId, windowId: group.windowId, groupId: -1 });
    const other = (await tabs.join(otherId, "handed")).handle;
    await f.claim(other, foreign);
    for (const [tab, owner] of [[f.release.tab, route], [sibling, route], [other, foreign]]) {
      await f.result(plan("cdp", { tab, commands: [read] }), owner);
    }
    assert.ok(agent.baselines.has(target));
    assert.equal(chrome.sentinels.get(`${target}:0`).send("sample").enabled, true);
    const siblingBaseline = agent.baselines.get(1);
    const otherBaseline = agent.baselines.get(otherId);
    agent.blankNavigations.set(target, "synthetic");

    const ungroup = chrome.tabs.ungroup;
    if (timing === "before acknowledgement") chrome.tabs.ungroup = async id => { await ungroup(id); f.observeGroup(-1, id); };
    chrome.calls.length = 0;
    const call = f.begin(f.release);
    assert.deepEqual(await attached(call), { type: "attached", extension_revision: EXTENSION_REVISION });
    assert.deepEqual(ungroupCalls(chrome), []);
    call.dispatch();
    assert.deepEqual(await call.terminal(), {
      type: "completed", result: { tab: f.release.tab, connection_epoch: connectionEpoch, extension_revision: EXTENSION_REVISION },
      detached: true, input_dispatched: false,
    });
    if (timing === "after acknowledgement") f.observeGroup(-1);
    assert.deepEqual(ungroupCalls(chrome), [["ungroup", target]]);
    assert.deepEqual(chrome.calls.filter(([name, , message]) => name !== "get" && name !== "ungroup" && !(name === "sentinel" && message.operation === "disable")), []);
    assert.equal(chrome.tabData.get(target).groupId, -1);
    for (const map of [tabs.tabs, agent.claims, agent.baselines, agent.blankNavigations, epochs.records]) assert.equal(map.has(target), false);
    assert.equal(chrome.sentinels.get(`${target}:0`).send("sample"), undefined);
    assert.deepEqual((await chrome.storage.local.get("agentGroupRecord")).agentGroupRecord.groups[0].members, [1, otherId]);
    assert.equal((await f.status()).some(tab => tab.tab === f.release.tab), false);
    refusal(await f.invoke(f.release), "unknown_tab");
    assert.equal(agent.baselines.get(1), siblingBaseline);
    assert.equal(agent.baselines.get(otherId), otherBaseline);
    await f.result(plan("cdp", { tab: sibling, commands: [read] }));
    await f.result(plan("cdp", { tab: other, commands: [read] }), foreign);
    assert.deepEqual(ungroupCalls(chrome), [["ungroup", target]]);
  });
}

for (const timing of ["during ungroup", "during postcondition lookup"]) {
  test(`return the last tab when the group disappears ${timing}`, checks, async t => {
    const f = await fixture(t);
    const { chrome, tabs } = f;
    const group = tabs.groups.latest();
    const removeGroup = () => {
      chrome.groups.delete(group.id);
      chrome.tabGroups.onRemoved.emit(group);
      f.observeGroup(-1);
    };
    const ungroup = chrome.tabs.ungroup;
    chrome.tabs.ungroup = async id => {
      await ungroup(id);
      if (timing === "during ungroup") removeGroup();
      else {
        const get = chrome.tabs.get;
        chrome.tabs.get = async tabId => { chrome.tabs.get = get; removeGroup(); return get(tabId); };
      }
    };
    assert.deepEqual(await f.result(f.release), { tab: f.release.tab, connection_epoch: connectionEpoch, extension_revision: EXTENSION_REVISION });
    assert.deepEqual(ungroupCalls(chrome), [["ungroup", target]]);
    assert.equal(tabs.groups.latest(), null);
    assert.equal((await chrome.storage.session.get("agentGroup")).agentGroup, null);
    assert.deepEqual(await f.status(), []);
  });
}

for (const reason of ["withdrawal", "cancellation"]) {
  test(`${reason} while the dispatch membership check is pending issues no ungroup`, checks, async t => {
    const f = await fixture(t);
    const call = f.begin(f.release);
    await attached(call);
    const get = f.chrome.tabs.get;
    const checking = deferred();
    const resume = deferred();
    f.chrome.tabs.get = async id => {
      f.chrome.tabs.get = get;
      const tab = await get(id);
      checking.resolve();
      await resume.promise;
      return tab;
    };
    call.dispatch();
    await checking.promise;
    if (reason === "withdrawal") f.observeGroup(-1);
    else call.cancel();
    resume.resolve();
    const reply = await call.terminal();
    if (reason === "withdrawal") {
      refusal(reply, "tab_not_in_agent_group");
      assert.deepEqual(await f.status(), []);
    } else {
      assert.deepEqual(reply, { type: "cancelled", detached: true, input_dispatched: false });
      assert.equal((await f.status())[0].claimed, true);
    }
    assert.deepEqual(ungroupCalls(f.chrome), []);
  });
}

function pauseUngroup(chrome) {
  const started = deferred();
  const resume = deferred();
  const ungroup = chrome.tabs.ungroup;
  chrome.tabs.ungroup = async id => {
    await ungroup(id);
    started.resolve();
    await resume.promise;
  };
  return { started: started.promise, resume: resume.resolve };
}

test("cancel after ungroup waits for settlement without admitting close or another release", checks, async t => {
  const f = await fixture(t);
  const paused = pauseUngroup(f.chrome);
  const call = f.begin(f.release);
  await attached(call);
  call.dispatch();
  await paused.started;
  call.cancel();
  f.observeGroup(-1);
  try {
    refusal(await f.invoke(plan("close")), "action_busy");
    refusal(await f.invoke(f.release), "action_busy");
    assert.deepEqual(call.frames().map(body => body.type), ["attached", "dispatched"]);
  } finally { paused.resume(); }
  assert.deepEqual(await call.terminal(), { type: "cancelled", detached: true, input_dispatched: false });
  assert.deepEqual(await f.status(), []);
  assert.deepEqual(ungroupCalls(f.chrome), [["ungroup", target]]);
});

test("cancel deadline drops the connection and stale completion cannot touch a new claim", checks, async t => {
  const f = await fixture(t);
  const sibling = (await f.tabs.join(1, "handed")).handle;
  await f.claim(sibling);
  const paused = pauseUngroup(f.chrome);
  try {
    const call = f.begin(f.release);
    await attached(call);
    call.dispatch();
    await paused.started;
    const disconnected = deferred();
    f.bridge.port.onDisconnect.addListener(disconnected.resolve);
    call.cancel();
    await disconnected.promise;
    assert.deepEqual(call.frames().map(body => body.type), ["attached", "dispatched"]);
    assert.equal(f.bridge.port, null);
    await f.reconnect();
    const fresh = await rehand(f);
    assert.equal((await f.status()).find(tab => tab.tab === sibling).claimed, false);
    await f.claim(fresh.handle);
    const epoch = f.epochs.records.get(target);
    paused.resume();
    await turn();
    assert.equal(f.tabs.tabs.get(target), fresh);
    assert.equal(f.epochs.records.get(target), epoch);
    assert.equal((await f.status()).find(tab => tab.tab === fresh.handle).claimed, true);
    assert.deepEqual(ungroupCalls(f.chrome), [["ungroup", target]]);
  } finally { paused.resume(); }
});

async function rehand(f) {
  const group = f.tabs.groups.latest();
  f.observeGroup(-1);
  // Only a lookup that finds the tab in no group withdraws it. Let that one
  // finish before the person hands the tab over again.
  await f.tabs.rechecking.get(target);
  f.observeGroup(group.id);
  await f.tabs.adoptMember(target);
  const replacement = f.tabs.tabs.get(target);
  assert.notEqual(replacement.handle, f.release.tab);
  return replacement;
}

test("acknowledged ungroup cannot return a re-handed tab or clear its fresh custody", checks, async t => {
  const f = await fixture(t);
  const paused = pauseUngroup(f.chrome);
  const call = f.begin(f.release);
  await attached(call);
  call.dispatch();
  await paused.started;
  let replacement;
  try { replacement = await rehand(f); }
  finally { paused.resume(); }
  refusal(await call.terminal(), "tab_release_unconfirmed");
  assert.equal(f.tabs.tabs.get(target), replacement);
  assert.deepEqual((await f.status()).map(({ tab, claimed }) => ({ tab, claimed })), [{ tab: replacement.handle, claimed: false }]);
  await f.claim(replacement.handle);
  assert.deepEqual(ungroupCalls(f.chrome), [["ungroup", target]]);
});

for (const observed of ["still a member", "outside the group", "gone"]) {
  test(`rejected ungroup with the tab ${observed}`, checks, async t => {
    const f = await fixture(t);
    const { chrome, agent, tabs } = f;
    await f.result(plan("cdp", { tab: f.release.tab, commands: [read] }));
    const baseline = agent.baselines.get(target);
    assert.ok(baseline);
    const original = chrome.tabData.get(target);
    const groupId = original.groupId;
    chrome.tabs.ungroup = async id => {
      chrome.calls.push(["ungroup", id]);
      if (observed === "outside the group") original.groupId = -1;
      if (observed === "gone") chrome.tabData.delete(id);
      throw new Error("synthetic rejection");
    };
    const reply = await f.invoke(f.release);
    if (observed === "still a member") {
      refusal(reply, "tab_release_refused");
      assert.equal(tabs.tabs.get(target), f.record);
      assert.equal(agent.baselines.get(target), baseline);
      assert.equal((await f.status())[0].claimed, true);
    } else {
      refusal(reply, "tab_release_unconfirmed");
      assert.equal(tabs.tabs.has(target), false);
      assert.equal(agent.baselines.has(target), false);
      if (observed === "outside the group") {
        original.groupId = groupId; // Re-entry without onUpdated.
        const [fresh] = await f.status();
        assert.notEqual(fresh.tab, f.release.tab);
        assert.equal(fresh.claimed, false);
        await f.claim(fresh.tab);
      } else assert.deepEqual(await f.status(), []);
      refusal(await f.invoke(f.release), "unknown_tab");
    }
    assert.deepEqual(ungroupCalls(chrome), [["ungroup", target]]);
  });
}

test("acknowledged ungroup without a live postcondition is not success", checks, async t => {
  const f = await fixture(t);
  const ungroup = f.chrome.tabs.ungroup;
  f.chrome.tabs.ungroup = async id => {
    await ungroup(id);
    f.chrome.tabData.delete(id);
    f.chrome.tabs.onRemoved.emit(id);
  };
  refusal(await f.invoke(f.release), "tab_release_unconfirmed");
  assert.deepEqual(ungroupCalls(f.chrome), [["ungroup", target]]);
  assert.deepEqual(await f.status(), []);
});

for (const stage of ["eligible", "reconcile", "list"]) {
  test(`delayed negative ${stage} lookup must not withdraw a fresh record`, checks, async t => {
    const f = await fixture(t);
    const { chrome } = f;
    const checking = deferred();
    const resume = deferred();
    if (stage === "reconcile") {
      const query = chrome.tabs.query;
      chrome.tabs.query = async filter => {
        chrome.tabs.query = query;
        const oldMembers = (await query(filter)).filter(tab => tab.id !== target);
        checking.resolve();
        await resume.promise;
        return oldMembers;
      };
    } else {
      const get = chrome.tabs.get;
      chrome.tabs.get = async id => {
        chrome.tabs.get = get;
        const oldTab = await get(id);
        checking.resolve();
        await resume.promise;
        return { ...oldTab, groupId: -1 };
      };
    }
    const active = stage === "eligible"
      ? f.tabs.eligible(target).then(() => null, error => error.reason)
      : f.status(); // The revision probe uses this same native status path.
    await checking.promise;
    let fresh;
    try { fresh = await rehand(f); }
    finally { resume.resolve(); }
    const observed = await active;
    if (stage === "eligible") assert.equal(observed, "tab_not_in_agent_group");
    else assert.equal(observed.some(tab => tab.tab === f.release.tab), false);
    assert.equal(f.tabs.tabs.get(target), fresh);
    assert.deepEqual((await f.status()).map(tab => [tab.tab, tab.claimed]), [[fresh.handle, false]]);
    refusal(await f.invoke(f.release), "unknown_tab");
    assert.deepEqual(ungroupCalls(chrome), []);
  });
}

test("status drops a handle replaced while checking a later tab", checks, async t => {
  const f = await fixture(t);
  const sibling = (await f.tabs.join(1, "handed")).handle;
  const checking = deferred();
  const resume = deferred();
  const get = f.chrome.tabs.get;
  f.chrome.tabs.get = async id => {
    const tab = await get(id);
    if (id === 1) { checking.resolve(); await resume.promise; }
    return tab;
  };
  const probing = f.status();
  await checking.promise;
  let replacement;
  try { replacement = await rehand(f); }
  finally { resume.resolve(); }
  assert.deepEqual((await probing).map(tab => tab.tab), [sibling]);
  assert.ok((await f.status()).some(tab => tab.tab === replacement.handle));
});
