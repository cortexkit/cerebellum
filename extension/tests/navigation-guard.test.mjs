import assert from "node:assert/strict";
import { test } from "node:test";
import { publicSiteRules } from "../dnr-grants.mjs";
import { navigationMatcher, webOrigin } from "../navigation-guard.mjs";
import { BrowserEvents } from "../events.mjs";
import { PopupNavigationRules } from "../popup-navigation-rules.mjs";
import { guardPolicy, route, setup as setupExtension, turn } from "./harness.mjs";
import { deferred } from "./fake-chrome.mjs";

const policy = guardPolicy();

async function setup() {
  const f = await setupExtension();
  f.agent.popupNavigationRules = new PopupNavigationRules(f.chrome, 0);
  return f;
}

test("popup document rules remain after settle detaches the debugger", async t => {
  const f = await setupExtension();
  t.after(() => f.agent.popupNavigationRules.active?.close());
  f.chrome.tabData.get(2).status = "complete";
  const epoch = (await f.fresh()).interaction_epoch;
  await f.run({ ...f.input(epoch), navigation_guard: policy });
  assert.equal(f.agent.active.size, 0, "the debugger plan finished");
  assert.ok((await f.chrome.declarativeNetRequest.getSessionRules()).some(rule => rule.action.type === "block"),
    "an activation-triggered popup can still open after settle");
});

test("the same policy reuses its scope; a different one waits for Chrome to remove it", async t => {
  const { chrome } = await setup();
  const rules = new PopupNavigationRules(chrome, 10_000);
  const first = await rules.reserve(2, policy);
  t.after(() => rules.active?.close());
  await first.arm();
  first.noteInput();
  first.release();
  const second = await rules.reserve(2, { ...policy, settle: { ms: 10, quiet_ms: 1 } });
  assert.equal(first, second);
  const wait = deferred();
  const different = rules.reserve(2, guardPolicy({ origins: ["https://example.com", "https://different.example"] }), changed => {
    wait.resolve();
    return changed;
  });
  await wait.promise;
  assert.equal(rules.active, second);
  second.noteInput();
  second.release();
  assert.equal(rules.active, second, "new input extended the same scope");
  await second.close();
  assert.notEqual(await different, second);
  assert.deepEqual(await chrome.declarativeNetRequest.getSessionRules(), []);
});

test("a tab joining the Agent group invalidates an otherwise identical rule scope", async t => {
  const { chrome, tabs } = await setup();
  const rules = new PopupNavigationRules(chrome, 10_000);
  t.after(() => rules.active?.close());
  chrome.tabData.set(3, { id: 3 });
  const first = await rules.reserve(2, policy, undefined, () => tabs.groups.ids());
  await first.arm();
  assert.ok((await chrome.declarativeNetRequest.getSessionRules())[0].condition.excludedTabIds.includes(3));
  first.noteInput();
  first.release();
  chrome.tabData.get(3).groupId = tabs.groups.latest().id;
  const second = await rules.reserve(2, policy, async () => first.close(), () => tabs.groups.ids());
  await second.arm();
  assert.ok(!(await chrome.declarativeNetRequest.getSessionRules())[0].condition.excludedTabIds?.includes(3));
  assert.notEqual(first, second);
});

test("an unconfirmed replacement cannot validate membership or release a scope for reuse", { timeout: 2000 }, async t => {
  const { chrome, tabs } = await setup();
  const rules = new PopupNavigationRules(chrome, 10_000);
  chrome.tabData.set(3, { id: 3 });
  const first = await rules.reserve(2, policy, undefined, () => tabs.groups.ids());
  t.after(() => rules.active?.close());
  await first.arm();
  const inventoryKey = first.inventoryKey;
  const dnr = chrome.declarativeNetRequest;
  const update = dnr.updateSessionRules;
  const started = deferred();
  const commit = deferred();
  dnr.updateSessionRules = async change => {
    if (change.addRules) {
      started.resolve();
      await commit.promise;
    }
    return update(change);
  };
  chrome.tabData.get(3).groupId = tabs.groups.latest().id;
  const rearm = first.rearm();
  await started.promise;
  first.noteInput();
  first.release();
  const early = [];
  const membership = first.groupIsCurrent().then(value => { early.push("membership"); return value; });
  const arm = first.arm().then(() => { early.push("arm"); });
  const reuse = rules.reserve(2, policy, changed => changed, () => tabs.groups.ids())
    .then(value => { early.push("reuse"); return value; });
  try {
    await turn();
    assert.deepEqual(early, [], "no caller can trust rules that Chrome has not confirmed");
    assert.equal(first.inventoryKey, inventoryKey);
    assert.equal(first.groupMembers.has(3), false);
    assert.deepEqual(first.excludedTabIds, [1, 3]);
    assert.deepEqual((await dnr.getSessionRules())[0].condition.excludedTabIds, [1, 3]);
  } finally { commit.resolve(); }
  await rearm;
  assert.equal(await membership, true);
  await arm;
  assert.equal(await reuse, first);
  assert.notEqual(first.inventoryKey, inventoryKey);
  assert.equal(first.groupMembers.has(3), true);
  assert.deepEqual(first.excludedTabIds, [1]);
  assert.deepEqual((await dnr.getSessionRules())[0].condition.excludedTabIds, [1]);
});

test("Agent-group membership changing after a reused inventory is re-armed before input", async t => {
  const f = await setupExtension();
  t.after(() => f.agent.popupNavigationRules.active?.close());
  new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent).listen();
  const joining = { id: 3, windowId: 3, groupId: -1 };
  f.chrome.tabData.set(3, joining);
  f.chrome.tabData.get(2).status = "complete";
  await f.run({ ...f.input((await f.fresh()).interaction_epoch), navigation_guard: policy });
  const dnr = f.chrome.declarativeNetRequest;
  assert.ok((await dnr.getSessionRules())[0].condition.excludedTabIds.includes(3));
  const send = f.chrome.debugger.sendCommand;
  let exclusionsAtPress;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    if (method === "Fetch.enable") {
      joining.groupId = f.tabs.groups.latest().id;
      // Chrome may send a position event without changeInfo.groupId.
      f.chrome.tabs.onMoved.emit(3, { windowId: 3, fromIndex: 0, toIndex: 2 });
    }
    if (method === "Input.dispatchMouseEvent" && params.type === "mousePressed") {
      exclusionsAtPress = (await dnr.getSessionRules())[0].condition.excludedTabIds;
    }
    return send(target, method, params);
  };
  await f.run({ ...f.input((await f.fresh()).interaction_epoch), navigation_guard: policy });
  assert.deepEqual(exclusionsAtPress, [1]);
});

test("guarded input re-arms when Chrome misses the group event for a newly grouped tab", async () => {
  const f = await setup();
  const joining = { id: 3, windowId: 3, groupId: -1 };
  f.chrome.tabData.set(3, joining);
  f.chrome.tabData.get(2).status = "complete";
  const send = f.chrome.debugger.sendCommand;
  let exclusionsAtPress;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    if (method === "Fetch.enable") joining.groupId = f.tabs.groups.latest().id;
    if (method === "Input.dispatchMouseEvent" && params.type === "mousePressed") {
      exclusionsAtPress = (await f.chrome.declarativeNetRequest.getSessionRules())[0].condition.excludedTabIds;
    }
    return send(target, method, params);
  };
  await f.run({ ...f.input((await f.fresh()).interaction_epoch), navigation_guard: policy });
  assert.deepEqual(exclusionsAtPress, [1]);
});

for (const [failure, outcome, hints = 0] of [
  [null, "current guard rules"], ["inventory", "no exclusions after rearm fails"],
  ["write", "no exclusions after Chrome rejects the rearm"], ["fallback", "the last rules when Chrome rejects both writes"],
  [null, "refreshed rules after a hint overtakes the cleanup query", 1],
  [null, "no exclusions after a hint also overtakes the cleanup retry", 2],
]) {
  test(`cancelled press releases with ${outcome}`, async t => {
    const f = await setupExtension();
    const rules = f.agent.popupNavigationRules;
    t.after(() => rules.active?.close());
    const joining = { id: 3, windowId: 3, groupId: -1 };
    f.chrome.tabData.set(3, joining);
    const pressed = deferred();
    const pendingPress = deferred();
    if (hints) new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent).listen();
    let cleaningUp = false;
    let cleanupQueries = 0;
    const query = f.chrome.tabs.query;
    f.chrome.tabs.query = async options => {
      if (failure === "inventory" && joining.groupId === f.tabs.groups.latest().id && !Object.keys(options).length) {
        throw new Error("cannot read the full inventory");
      }
      const sample = await query(options);
      if (hints && cleaningUp && options.groupId === f.tabs.groups.latest().id && ++cleanupQueries <= hints) {
        // Chrome returns the old membership even though the hint has already
        // arrived. The retry can also be invalidated without a visible change.
        joining.groupId = f.tabs.groups.latest().id;
        f.chrome.tabGroups.onMoved.emit(f.tabs.groups.latest());
      }
      return sample;
    };
    const dnr = f.chrome.declarativeNetRequest;
    const update = dnr.updateSessionRules;
    dnr.updateSessionRules = async change => {
      if (joining.groupId === f.tabs.groups.latest().id && change.addRules
          && (failure === "fallback" || (failure === "write" && change.addRules[0].condition.excludedTabIds))) {
        throw new Error("Chrome rejected the replacement rules");
      }
      return update(change);
    };
    const send = f.chrome.debugger.sendCommand;
    const releaseRules = [];
    f.chrome.debugger.sendCommand = async (target, method, params) => {
      if (method === "Input.dispatchMouseEvent" && params.type === "mousePressed") {
        pressed.resolve();
        return pendingPress.promise;
      }
      if (method === "Input.dispatchMouseEvent" && params.type === "mouseReleased") {
        releaseRules.push(await f.chrome.declarativeNetRequest.getSessionRules());
      }
      return send(target, method, params);
    };
    const state = await f.agent.prepare(route, { ...f.input((await f.fresh()).interaction_epoch), navigation_guard: policy }, 50);
    const execution = assert.rejects(f.agent.execute(state), { reason: "cancelled" });
    await pressed.promise;
    cleaningUp = true;
    if (!hints) joining.groupId = f.tabs.groups.latest().id;
    try { await f.agent.cancel(state); } finally { pendingPress.resolve({}); }
    await execution;
    assert.equal(releaseRules.length, 1, "the owed release is sent exactly once");
    const excluded = failure === "fallback" ? [1, 3] : failure === null && hints < 2 ? [1] : undefined;
    assert.deepEqual(releaseRules[0].map(rule => [rule.action.type, rule.condition.excludedTabIds]), [
      ["block", excluded], ["allow", excluded],
    ]);
    if (hints) assert.equal(cleanupQueries, 2);
    if (failure === "fallback") {
      const formerScope = rules.active;
      // Restore the original inventory so the inventory check alone would
      // let a subsequent plan reuse the damaged lease.
      joining.groupId = -1;
      const fresh = await rules.reserve(2, policy, () => formerScope.close(), () => f.tabs.groups.ids());
      assert.notEqual(fresh, formerScope);
      await fresh.arm();
    }
  });
}

test("a changed frame inventory invalidates an otherwise identical rule scope", async t => {
  const { chrome } = await setup();
  const rules = new PopupNavigationRules(chrome, 10_000);
  t.after(() => rules.active?.close());
  let childUrl = "https://before.example/frame";
  chrome.webNavigation.getAllFrames = async () => [
    { frameId: 0, url: "https://example.com/" }, { frameId: 9, parentFrameId: 0, url: childUrl },
  ];
  const first = await rules.reserve(2, policy);
  await first.arm();
  first.noteInput();
  first.release();
  childUrl = "https://after.example/frame";
  const second = await rules.reserve(2, policy, async () => first.close());
  await second.arm();
  assert.deepEqual((await chrome.declarativeNetRequest.getSessionRules())[0].condition.initiatorDomains,
    ["after.example", "example.com"]);
  assert.notEqual(first, second);
});

test("rule removal retries without releasing the previous scope too early", async () => {
  const { chrome } = await setup();
  const rules = new PopupNavigationRules(chrome);
  const scope = await rules.reserve(2, policy);
  await scope.arm();
  const dnr = chrome.declarativeNetRequest;
  const update = dnr.updateSessionRules;
  let attempts = 0;
  dnr.updateSessionRules = async change => {
    if (!change.addRules && ++attempts <= 2) throw new Error("temporary removal failure");
    return update(change);
  };
  await scope.release();
  await assert.rejects(rules.reserve(2, policy), { reason: "navigation_guard_busy" });
  assert.notEqual((await dnr.getSessionRules()).length, 0);
  const next = await rules.reserve(2, policy, changed => changed);
  assert.notEqual(next, scope);
  assert.equal(attempts, 3);
  assert.deepEqual(await dnr.getSessionRules(), []);
  await next.release();
});

test("pre-request popup rules are installed before input and cover settle", async () => {
  const f = await setup();
  f.chrome.tabData.get(2).status = "complete";
  const epoch = (await f.fresh()).interaction_epoch;
  const dnr = f.chrome.declarativeNetRequest;
  f.chrome.tabData.set(3, { id: 3, url: "https://example.com/another-page", windowId: 5 });
  const send = f.chrome.debugger.sendCommand;
  const get = f.chrome.tabs.get;
  let rulesDuringInput;
  let rulesDuringSettle;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    if (method === "Input.dispatchMouseEvent" && params.type === "mouseReleased") rulesDuringInput = await dnr.getSessionRules();
    return send(target, method, params);
  };
  f.chrome.tabs.get = async id => {
    if (rulesDuringInput && !rulesDuringSettle) rulesDuringSettle = await dnr.getSessionRules();
    return get(id);
  };
  await f.run({ ...f.input(epoch), navigation_guard: guardPolicy({
    origins: ["https://example.com", "http://127.0.0.1:8080", "https://*.example.net"],
  }) });
  const condition = { initiatorDomains: ["127.0.0.1", "example.com"], resourceTypes: ["main_frame", "sub_frame"], excludedTabIds: [1, 3] };
  assert.deepEqual(rulesDuringInput, [
    { id: 1, priority: 1, action: { type: "block" }, condition },
    { id: 2, priority: 6, action: { type: "allow" }, condition: { ...condition, urlFilter: "|https://example.com/", isUrlFilterCaseSensitive: true } },
    { id: 3, priority: 6, action: { type: "allow" }, condition: { ...condition, urlFilter: "|http://127.0.0.1:8080/", isUrlFilterCaseSensitive: true } },
  ]);
  assert.deepEqual(rulesDuringSettle, rulesDuringInput);
  assert.deepEqual(await dnr.getSessionRules(), []);
});

test("arm reads initiator hosts from both the page and its current frames", async () => {
  const { chrome } = await setup();
  chrome.webNavigation.getAllFrames = async () => [
    { frameId: 0, url: "https://example.com/page" },
    { frameId: 17, url: "https://iframe.example:33/child" },
  ];
  const scope = await new PopupNavigationRules(chrome).reserve(2, policy);
  await scope.arm();
  try {
    const rules = await chrome.declarativeNetRequest.getSessionRules();
    assert.deepEqual(rules[0].condition.initiatorDomains, ["example.com", "iframe.example"]);
  } finally { await scope.close(); }
});

test("Chrome domain keys omit the DNS root dot without changing exact grants", async t => {
  const { chrome } = await setup();
  const origin = "https://intranet.example.";
  chrome.webNavigation.getAllFrames = async () => [{ frameId: 0, url: `${origin}/root` }];
  const scope = await new PopupNavigationRules(chrome).reserve(2, guardPolicy({
    origins: [origin], domains: ["trusted.example."],
    public_sites: { rules: "test", excluded_suffixes: ["local.test."] },
  }));
  t.after(() => scope.close());
  await scope.arm();
  await scope.include("intranet.example");
  const rules = await chrome.declarativeNetRequest.getSessionRules();
  for (const rule of rules) assert.deepEqual(rule.condition.initiatorDomains, ["intranet.example", "test", "trusted.example"]);
  assert.ok(rules.some(rule => rule.condition.urlFilter === `|${origin}/`));
  assert.ok(rules.some(rule => rule.action.type === "allow" && rule.condition.requestDomains?.includes("trusted.example")));
  assert.ok(rules.some(rule => rule.action.type === "block" && rule.condition.requestDomains?.includes("local.test")));
  assert.equal(navigationMatcher({ origins: [origin], domains: [] })(new URL("https://intranet.example/")), false);
});

test("unrepresentable web frame initiators refuse before dispatch", async () => {
  for (const host of [".", "valid.example..", "invalid_label.example", `${"a".repeat(64)}.example`]) {
    const f = await setup();
    const epoch = (await f.fresh()).interaction_epoch;
    f.chrome.webNavigation.getAllFrames = async () => [{ frameId: 0, url: `https://${host}/` }];
    await assert.rejects(f.run({ ...f.input(epoch), navigation_guard: policy }), { reason: "cdp_error" }, host);
    assert.ok(!f.chrome.calls.some(call => call[2] === "Input.dispatchMouseEvent"), host);
    assert.deepEqual(await f.chrome.declarativeNetRequest.getSessionRules(), [], host);
  }
});

test("an earlier popup, its descendants and Agent-group tabs are not exempt", async () => {
  const { chrome, tabs } = await setup();
  chrome.tabData.set(3, { id: 3, openerTabId: 2 });
  chrome.tabData.set(4, { id: 4, openerTabId: 3 });
  chrome.tabData.set(5, { id: 5, groupId: tabs.groups.latest().id });
  chrome.tabData.set(6, { id: 6, openerTabId: 1 });
  const scope = await new PopupNavigationRules(chrome).reserve(2, policy, undefined, () => tabs.groups.ids());
  try {
    await scope.arm();
    const [block] = await chrome.declarativeNetRequest.getSessionRules();
    assert.deepEqual(block.condition.excludedTabIds, [1, 6]);
  } finally { await scope.close(); }
});

test("a client-blocked popup that is not yet handed over reports only a stop", async () => {
  const f = await setup();
  f.chrome.tabData.get(2).status = "complete";
  const epoch = (await f.fresh()).interaction_epoch;
  const send = f.chrome.debugger.sendCommand;
  const navigation = f.chrome.webNavigation;
  f.chrome.debugger.sendCommand = (target, method, params) => {
    if (method === "Input.dispatchMouseEvent" && params.type === "mouseReleased") {
      navigation.onCreatedNavigationTarget.emit({ sourceTabId: 1, tabId: 6 });
      navigation.onErrorOccurred.emit({ tabId: 6, error: "net::ERR_BLOCKED_BY_CLIENT", url: "https://unrelated.example/" });
      navigation.onCreatedNavigationTarget.emit({ sourceTabId: 2, tabId: 7 });
      navigation.onErrorOccurred.emit({ tabId: 7, error: "net::ERR_BLOCKED_BY_CLIENT", url: "https://denied.example/path" });
    }
    return send(target, method, params);
  };
  await assert.rejects(f.run({ ...f.input(epoch), navigation_guard: policy }), error => error.reason === "navigation_blocked"
    && !Object.hasOwn(error.detail, "origin") && error.detail.input_dispatched === true);
  assert.equal(navigation.onCreatedNavigationTarget.listeners.size, 0);
});

test("a taken-back popup remains guarded but its blocked navigation is private", async () => {
  const f = await setup();
  f.chrome.tabData.set(7, { id: 7, openerTabId: 2, windowId: 3, groupId: -1 });
  const popup = await f.tabs.join(7, "handed");
  await f.run({ version: 2, action: "claim_tab", tab: popup.handle });
  assert.equal(await f.tabs.toggle(7), false);
  const epoch = (await f.fresh()).interaction_epoch;
  const send = f.chrome.debugger.sendCommand;
  const origin = "https://private.example";
  let blockRule;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    if (method === "Input.dispatchMouseEvent" && params.type === "mouseReleased") {
      [blockRule] = await f.chrome.declarativeNetRequest.getSessionRules();
      f.chrome.webNavigation.onErrorOccurred.emit({ tabId: 7, error: "net::ERR_BLOCKED_BY_CLIENT", url: `${origin}/private-path` });
    }
    return send(target, method, params);
  };
  await assert.rejects(f.run({ ...f.input(epoch), navigation_guard: guardPolicy({ origins: ["https://example.com", origin] }) }), error => {
    assert.equal(error.reason, "navigation_blocked");
    assert.equal(error.detail.input_dispatched, true);
    assert.equal(Object.hasOwn(error.detail, "origin"), false);
    assert.ok(!JSON.stringify(error.detail).includes("private"));
    return true;
  });
  assert.equal(blockRule.action.type, "block");
  assert.ok(!blockRule.condition.excludedTabIds?.includes(7));
});

test("reused rules still attribute an earlier popup block detected during the final read", async t => {
  const f = await setupExtension();
  t.after(() => f.agent.popupNavigationRules.active?.close());
  f.chrome.tabData.get(2).status = "complete";
  f.chrome.tabData.set(7, { id: 7, openerTabId: 2, windowId: 3, groupId: -1 });
  const popup = await f.tabs.join(7, "handed");
  await f.run({ version: 2, action: "claim_tab", tab: popup.handle });
  const send = f.chrome.debugger.sendCommand;
  const navigation = f.chrome.webNavigation;
  f.chrome.debugger.sendCommand = (target, method, params) => {
    if (method === "Input.dispatchMouseEvent" && params.type === "mouseReleased") {
      navigation.onCreatedNavigationTarget.emit({ sourceTabId: 2, tabId: 7 });
    }
    return send(target, method, params);
  };
  const first = (await f.fresh()).interaction_epoch;
  await f.run({ ...f.input(first), navigation_guard: policy });
  assert.ok(f.agent.popupNavigationRules.active, "the second click will reuse the first scope");
  f.chrome.debugger.sendCommand = send;
  const second = (await f.fresh()).interaction_epoch;
  const sample = f.epochs.sample.bind(f.epochs);
  f.epochs.sample = (tabId, stage, ...rest) => {
    if (stage === "post_plan") {
      navigation.onErrorOccurred.emit({ tabId: 7, error: "net::ERR_BLOCKED_BY_CLIENT", url: "https://denied.example/path" });
    }
    return sample(tabId, stage, ...rest);
  };
  await assert.rejects(f.run({ ...f.input(second), navigation_guard: policy }), error => error.reason === "navigation_blocked"
    && error.detail.origin === "https://denied.example" && error.detail.input_dispatched === true);
});

test("worker startup removes abandoned session rules", async () => {
  const { chrome } = await setup();
  const dnr = chrome.declarativeNetRequest;
  await dnr.updateSessionRules({ addRules: [{ id: 101, action: { type: "block" }, condition: { initiatorDomains: ["old.example"] } }] });
  await new PopupNavigationRules(chrome).ready;
  assert.deepEqual(await dnr.getSessionRules(), []);
});

test("an exhausted session quota refuses before input without removing existing rules", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const dnr = f.chrome.declarativeNetRequest;
  dnr.MAX_NUMBER_OF_SESSION_RULES = 2;
  const existing = [{ id: 10, action: { type: "block" }, condition: { initiatorDomains: ["other.example"] } }];
  await dnr.updateSessionRules({ addRules: existing });
  await assert.rejects(f.run({ ...f.input(epoch), navigation_guard: policy }), { reason: "cdp_error" });
  assert.ok(!f.chrome.calls.some(call => call[2] === "Input.dispatchMouseEvent"));
  assert.deepEqual(await dnr.getSessionRules(), existing);
});

test("a granted document host joins the popup scope before its request continues", async () => {
  const f = await setup();
  f.chrome.tabData.get(2).status = "complete";
  const epoch = (await f.fresh()).interaction_epoch;
  const send = f.chrome.debugger.sendCommand;
  let continuedWith;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    if (method === "Input.dispatchMouseEvent" && params.type === "mouseReleased") {
      f.chrome.debugger.onEvent.emit(target, "Fetch.requestPaused", {
        requestId: "new-document", request: { url: "https://sub.granted.example/" }, resourceType: "Document",
      });
    }
    if (method === "Fetch.continueRequest" && params.requestId === "new-document") continuedWith = await f.chrome.declarativeNetRequest.getSessionRules();
    return send(target, method, params);
  };
  await f.run({ ...f.input(epoch), navigation_guard: guardPolicy({ domains: ["granted.example"] }) });
  assert.deepEqual(continuedWith.find(rule => rule.action.type === "block").condition.initiatorDomains, ["example.com", "granted.example", "sub.granted.example"]);
  assert.deepEqual(await f.chrome.declarativeNetRequest.getSessionRules(), []);
});

test("if Chrome declines a scope update the paused document is failed and existing rules are removed", async () => {
  const f = await setup();
  f.chrome.tabData.get(2).status = "complete";
  const epoch = (await f.fresh()).interaction_epoch;
  const dnr = f.chrome.declarativeNetRequest;
  const update = dnr.updateSessionRules;
  dnr.updateSessionRules = async change => {
    if (change.addRules?.[0].condition.initiatorDomains.includes("sub.granted.example")) throw new Error("rule update rejected");
    return update(change);
  };
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = (target, method, params) => {
    if (method === "Input.dispatchMouseEvent" && params.type === "mouseReleased") {
      f.chrome.debugger.onEvent.emit(target, "Fetch.requestPaused", {
        requestId: "uncovered-initiator", request: { url: "https://sub.granted.example/" }, resourceType: "Document",
      });
    }
    return send(target, method, params);
  };
  await assert.rejects(f.run({ ...f.input(epoch), navigation_guard: guardPolicy({ domains: ["granted.example"] }) }), { reason: "cdp_error" });
  assert.deepEqual(f.chrome.calls.filter(call => call[3]?.requestId === "uncovered-initiator").map(call => call[2]), ["Fetch.failRequest"]);
  assert.deepEqual(await dnr.getSessionRules(), []);
});

test("the grant matcher uses exact origins, HTTPS domain boundaries and listed public names", () => {
  const allows = url => navigationMatcher({
    origins: ["http://127.0.0.1:8080"],
    domains: ["approved.example"],
    public_sites: { rules: "com\nco.uk\ngithub.io\n*.ck\n!www.ck\n", excluded_suffixes: ["local", "localhost", "corp"] },
  })(webOrigin(url));
  for (const url of ["http://127.0.0.1:8080", "https://sub.approved.example", "http://example.com", "https://a.co.uk", "https://user.github.io", "https://a.b.ck", "https://www.ck"]) {
    assert.equal(allows(url), true, url);
  }
  for (const url of ["https://badapproved.example", "http://sub.approved.example", "https://approved.example:8080", "https://approved.example.evil", "http://localhost", "http://x.local", "http://x.corp", "http://0x7f000001", "http://192.168.1.1", "http://[::1]", "http://2130706433", "http://printer", "https://co.uk", "https://github.io", "https://a.ck", "https://example.com:8080"]) {
    assert.equal(allows(url), false, url);
  }
});

test("a predicted link can redirect to a domain-granted HTTPS host", async () => {
  const { chrome } = await setup();
  const scope = await new PopupNavigationRules(chrome).reserve(2, guardPolicy({
    origins: ["https://example.com", "https://login.example.net"], domains: ["example.net"],
  }));
  try {
    await scope.arm();
    const rules = await chrome.declarativeNetRequest.getSessionRules();
    const destination = new URL("https://accounts.example.net/welcome");
    assert.ok(rules.some(({ action, condition }) => action.type === "allow"
      && condition.requestDomains?.some(domain => destination.hostname.endsWith(`.${domain}`))
      && new RegExp(condition.regexFilter).test(destination.href)), "DNR must allow the granted redirect");
    const filter = new RegExp(rules.find(rule => rule.condition.requestDomains?.includes("example.net")).condition.regexFilter);
    for (const url of ["http://accounts.example.net/", "https://accounts.example.net:9443/", "https://accounts.example.net./"]) {
      assert.equal(filter.test(url), false, url);
    }
  } finally { await scope.close(); }
});

test("the grouped public-site rules agree with Fetch on exact, wildcard and exception suffixes", () => {
  const rules = "com\nuk\nco.uk\nio\ngithub.io\nck\n*.ck\n!www.ck\njp\n*.kawasaki.jp\n!city.kawasaki.jp\ncompute.example.com\nxn--p1ai\n";
  const sites = { rules, excluded_suffixes: ["local", "localhost", "corp", "excluded.com"] };
  const covered = navigationMatcher({ origins: [], domains: [], public_sites: sites });
  const { templates } = publicSiteRules(sites);
  assert.ok(templates.length < 1000, "even if every rule were a regex, it must fit Chrome's quota");
  const compiled = templates.map(({ priority, action, condition }) => ({
    priority, allow: action.type === "allow", pattern: condition.regexFilter && new RegExp(condition.regexFilter),
    domains: condition.requestDomains && new Set(condition.requestDomains),
  })).sort((a, b) => b.priority - a.priority);
  const compare = (value, restricted = false) => {
    const url = new URL(value);
    const labels = url.hostname.replace(/\.$/, "").split(".");
    const suffixes = labels.map((_, i) => labels.slice(i).join("."));
    const match = compiled.find(({ pattern, domains }) => (!pattern || pattern.test(url.href))
      && (!domains || suffixes.some(suffix => domains.has(suffix))));
    if (restricted) assert.equal(covered(url), true, `${url.href} is still covered by the grant`);
    assert.equal(match?.allow ?? false, !restricted && covered(url), url.href);
  };
  for (const row of rules.split(/\r?\n/).filter(line => line && !line.startsWith("//"))) {
    const bare = row.replace(/^!|^\*\./, "");
    for (const host of [bare, `a.${bare}`, `b.a.${bare}`]) compare(`https://${host}/`);
  }
  for (const authority of ["example.com.", "example.com:901", "not.excluded.com", "nas.corp", "k.invalid",
    "127.0.0.1", "127.1", "0x7f000001", "[::1]", "a.-dash.com", "dash-.com", "empty..com", "_bad.com", `${"a".repeat(64)}.com`]) {
    compare(`http://${authority}/`);
  }
  compare(`https://short.${"a".repeat(31)}.com/${"p".repeat(64)}`);
  compare(`https://short.${"a".repeat(16)}-${"a".repeat(15)}.com/`, true);
  compare(`https://${"a".repeat(63)}.com/`, true);
});

test("an unsupported public-site regex refuses before rule installation or input", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  f.chrome.declarativeNetRequest.isRegexSupported = async () => ({ isSupported: false });
  await assert.rejects(f.run({ ...f.input(epoch), navigation_guard: guardPolicy({
    public_sites: { rules: "com\n", excluded_suffixes: [] },
  }) }), { reason: "cdp_error" });
  assert.ok(!f.chrome.calls.some(call => call[2] === "Input.dispatchMouseEvent"));
  assert.deepEqual(await f.chrome.declarativeNetRequest.getSessionRules(), []);
});

test("a client-blocked granted navigation does not ask for another grant", async () => {
  const f = await setup();
  f.chrome.tabData.get(2).status = "complete";
  const epoch = (await f.fresh()).interaction_epoch;
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = (target, method, params) => {
    if (method === "Input.dispatchMouseEvent" && params.type === "mouseReleased") {
      f.chrome.webNavigation.onErrorOccurred.emit({ tabId: 2, url: "https://login.example.net/private", error: "net::ERR_BLOCKED_BY_CLIENT" });
    }
    return send(target, method, params);
  };
  await assert.rejects(f.run({ ...f.input(epoch), navigation_guard: guardPolicy({ domains: ["example.net"] }) }),
    error => error.reason === "granted_navigation_blocked" && error.detail.origin === "https://login.example.net"
      && error.detail.remedy.includes("hand the tab over") && error.detail.input_dispatched === true);
});

for (const child of [false, true]) {
  test(`blocks an uncovered ${child ? "out-of-process frame" : "main-frame redirect"} during settle and disables interception`, async () => {
    const f = await setup();
    f.chrome.tabData.get(2).status = "complete";
    const epoch = (await f.fresh()).interaction_epoch;
    const plan = { ...f.input(epoch), navigation_guard: policy };
    const order = [];
    const event = f.chrome.debugger.onEvent;
    const root = { tabId: 2 };
    const source = child ? { ...root, sessionId: "child" } : root;
    const pause = (target, requestId, url) => event.emit(target, "Fetch.requestPaused", { requestId, request: { url }, resourceType: "Document" });
    const send = f.chrome.debugger.sendCommand;
    f.chrome.debugger.sendCommand = async (target, method, params) => {
      order.push([target, method, params]);
      if (method === "Fetch.continueRequest" && params.requestId === "first") {
        setTimeout(() => pause(source, "second", "https://denied.example/secret?q=secret"), 5);
      }
      if (method === "Input.dispatchMouseEvent" && params.type === "mouseReleased") {
        pause({ tabId: 1 }, "person", "https://denied.example/");
        pause({ ...root, sessionId: "unrelated" }, "other-target", "https://denied.example/");
        if (child) {
          // A target that isn't waiting may send its first request immediately.
          f.chrome.debugger.attachChild(root, "child", { targetId: "child-frame", type: "iframe" }, () => {
            pause(source, "first", "https://example.com/redirect");
          });
        }
        else pause(source, "first", "https://example.com/redirect");
      }
      if (method === "Runtime.runIfWaitingForDebugger") pause(source, "first", "https://example.com/redirect");
      return send(target, method, params);
    };
    await assert.rejects(f.run(plan), error => error.reason === "navigation_blocked"
      && error.detail.origin === "https://denied.example" && error.detail.input_dispatched === true);
    assert.deepEqual(order.find(([, method]) => method === "Fetch.enable")[2], { patterns: [{ resourceType: "Document", requestStage: "Request" }] });
    assert.deepEqual(order.filter(([, method]) => ["Fetch.continueRequest", "Fetch.failRequest"].includes(method)), [
      [source, "Fetch.continueRequest", { requestId: "first" }],
      [source, "Fetch.failRequest", { requestId: "second", errorReason: "BlockedByClient" }],
    ]);
    assert.ok(order.some(([target, method]) => target.sessionId === source.sessionId && method === "Fetch.disable"));
    const count = order.length;
    pause(root, "after", "https://denied.example/");
    assert.equal(order.length, count);
  });
}

test("a client-blocked frame redirect wins over observer loss after input", async () => {
  const f = await setup();
  f.chrome.tabData.get(2).status = "complete";
  const { interaction_epoch } = await f.fresh();
  const navigationErrors = f.chrome.webNavigation.onErrorOccurred;
  const send = f.chrome.debugger.sendCommand;
  const sendMessage = f.chrome.tabs.sendMessage;
  let observerLost = false;
  f.chrome.tabs.sendMessage = (...args) => observerLost && args[1].operation === "sample"
    ? Promise.reject(new Error("Could not establish connection. Receiving end does not exist.")) : sendMessage(...args);
  f.chrome.debugger.sendCommand = (target, method, params) => {
    if (method === "DOM.focus") {
      observerLost = true;
      navigationErrors.emit({ tabId: 1, frameId: 17, error: "net::ERR_BLOCKED_BY_CLIENT", url: "https://unrelated.example/" });
      navigationErrors.emit({ tabId: 2, frameId: 17, error: "net::ERR_ABORTED", url: "https://aborted.example/" });
      navigationErrors.emit({ tabId: 2, frameId: 17, error: "net::ERR_BLOCKED_BY_CLIENT", url: "https://example.com/" });
      // The session rule stops the denied hop before Fetch can pause it.
      // Chrome reports a navigation error for the child with no observer.
      navigationErrors.emit({ tabId: 2, frameId: 17, error: "net::ERR_BLOCKED_BY_CLIENT", url: "https://denied.example/secret" });
    }
    return send(target, method, params);
  };
  await assert.rejects(f.run({
    ...f.cdp([{ method: "DOM.focus", params: { backendNodeId: 7 } }]),
    interaction_epoch, navigation_guard: policy,
  }), error => error.reason === "navigation_blocked" && error.detail.origin === "https://denied.example"
    && error.detail.input_dispatched === true);
  assert.equal(navigationErrors.listeners.size, 0);
  assert.deepEqual(await f.chrome.declarativeNetRequest.getSessionRules(), []);
});

test("cancel fails a document paused in cleanup instead of releasing it to the network", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const pressed = deferred();
  const pendingPress = deferred();
  const send = f.chrome.debugger.sendCommand;
  const detach = f.chrome.debugger.detach;
  const answers = [];
  let paused = false;
  const pause = target => {
    if (paused) return;
    paused = true;
    f.chrome.debugger.onEvent.emit(target, "Fetch.requestPaused", {
      requestId: "cancelled-document", request: { url: "https://denied.example/" }, resourceType: "Document",
    });
    f.chrome.debugger.onEvent.emit(target, "Fetch.requestPaused", {
      requestId: "unchecked-document", request: { url: "https://example.com/" }, resourceType: "Document",
    });
  };
  f.chrome.debugger.sendCommand = (target, method, params) => {
    if (method === "Input.dispatchMouseEvent" && params.type === "mousePressed") {
      pressed.resolve();
      return pendingPress.promise;
    }
    if (method === "Fetch.disable") pause(target);
    if (params?.requestId) answers.push([params.requestId, method]);
    return send(target, method, params);
  };
  f.chrome.debugger.detach = target => {
    pause(target);
    return detach(target);
  };
  const state = await f.agent.prepare(route, { ...f.input(epoch), navigation_guard: policy }, 50);
  const execution = assert.rejects(f.agent.execute(state), error => ["cancelled", "navigation_blocked"].includes(error.reason));
  await pressed.promise;
  await f.agent.cancel(state);
  pendingPress.resolve({});
  await execution;
  assert.deepEqual(answers, [
    ["cancelled-document", "Fetch.failRequest"],
    ["unchecked-document", "Fetch.failRequest"],
  ]);
  assert.deepEqual(await f.chrome.declarativeNetRequest.getSessionRules(), []);
});

test("Fetch setup failure refuses before input", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = (target, method, params) => method === "Fetch.enable"
    ? Promise.reject(new Error("Fetch unavailable")) : send(target, method, params);
  await assert.rejects(f.run({ ...f.input(epoch), navigation_guard: policy }), { reason: "cdp_error" });
  assert.ok(!f.chrome.calls.some(call => call[2] === "Input.dispatchMouseEvent"));
  assert.equal(f.agent.active.size, 0);
  assert.deepEqual(await f.chrome.declarativeNetRequest.getSessionRules(), []);
});

test("cancel waits for a pending rule install and removes its rules", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const dnr = f.chrome.declarativeNetRequest;
  const update = dnr.updateSessionRules;
  const installing = deferred();
  const install = deferred();
  dnr.updateSessionRules = async change => {
    if (change.addRules) { installing.resolve(); await install.promise; }
    return update(change);
  };
  const state = await f.agent.prepare(route, { ...f.input(epoch), navigation_guard: policy }, 50);
  const execution = assert.rejects(f.agent.execute(state), { reason: "cancelled" });
  await installing.promise;
  const cancel = f.agent.cancel(state);
  await turn();
  install.resolve();
  await Promise.all([cancel, execution]);
  assert.ok(!f.chrome.calls.some(call => call[2] === "Input.dispatchMouseEvent"));
  assert.deepEqual(await dnr.getSessionRules(), []);
});

test("Chrome detaching the root debugger removes the rules during the plan", async () => {
  const f = await setup();
  new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent).listen();
  const epoch = (await f.fresh()).interaction_epoch;
  const dnr = f.chrome.declarativeNetRequest;
  const released = deferred();
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = (target, method, params) => {
    if (method === "Input.dispatchMouseEvent" && params.type === "mouseReleased") released.resolve();
    return send(target, method, params);
  };
  const plan = f.input(epoch);
  plan.commands.push({ method: "Extension.wait", params: { ms: 2000 } });
  const execution = assert.rejects(f.run({ ...plan, navigation_guard: policy }), { reason: "cancelled" });
  await released.promise;
  await turn();
  assert.notEqual((await dnr.getSessionRules()).length, 0);
  f.chrome.debugger.onDetach.emit({ tabId: 2 });
  await execution;
  assert.deepEqual(await dnr.getSessionRules(), []);
});

test("an unsuccessful debugger detach still removes the rules on cancellation", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const dnr = f.chrome.declarativeNetRequest;
  const pressed = deferred();
  const press = deferred();
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = (target, method, params) => {
    if (method === "Input.dispatchMouseEvent" && params.type === "mousePressed") {
      pressed.resolve();
      return press.promise;
    }
    return send(target, method, params);
  };
  f.chrome.debugger.detach = async () => { throw new Error("debugger detach failed"); };
  const state = await f.agent.prepare(route, { ...f.input(epoch), navigation_guard: policy }, 50);
  const execution = assert.rejects(f.agent.execute(state), { reason: "cancelled" });
  await pressed.promise;
  assert.notEqual((await dnr.getSessionRules()).length, 0);
  await assert.rejects(f.agent.cancel(state), /debugger detach failed/);
  press.resolve({});
  await execution;
  assert.deepEqual(await dnr.getSessionRules(), []);
});

test("present has its own fields without displacing a guarded frame-aware CDP plan", async () => {
  const f = await setup();
  f.chrome.allowPopupRecovery = true;
  f.chrome.tabData.get(2).status = "complete";
  const present = { version: 2, action: "present", tab: f.record.handle };
  await assert.rejects(f.run({ ...present, navigation_guard: policy }), { reason: "invalid_plan" });
  assert.ok(!f.chrome.calls.some(([kind]) => kind === "restoreTab"));
  assert.deepEqual(await f.run(present), { tab: present.tab, connection_epoch: 50 });
  const { interaction_epoch } = await f.fresh();
  const plan = {
    ...f.cdp([
      { method: "Page.getFrameTree", params: {} },
      { method: "DOM.enable", params: {} },
      { method: "DOM.focus", params: { backendNodeId: 7 } },
    ]),
    interaction_epoch,
    navigation_guard: policy,
  };
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = (target, method, params) => {
    if (method === "DOM.focus") {
      f.chrome.debugger.onEvent.emit(target, "Fetch.requestPaused", {
        requestId: "focus-nav", request: { url: "https://denied.example/next" }, resourceType: "Document",
      });
    }
    return send(target, method, params);
  };
  await assert.rejects(f.run(plan), error => error.reason === "navigation_blocked"
    && error.detail.origin === "https://denied.example" && error.detail.input_dispatched === true);
  assert.ok(f.chrome.calls.some(call => call[2] === "Fetch.failRequest" && call[3].requestId === "focus-nav"));
  assert.equal(f.chrome.calls.filter(([kind]) => kind === "restoreTab").length, 1);
});
