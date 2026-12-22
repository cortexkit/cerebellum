import assert from "node:assert/strict";
import { test } from "node:test";
import { deferred } from "./fake-chrome.mjs";

const route = { channel: 2, epoch: 1 };
const read = { method: "Page.getLayoutMetrics", params: {} };
import { press, release, setup } from "./harness.mjs";
import { BrowserEvents } from "../events.mjs";

const inputs = chrome => chrome.calls.filter(call => call[0] === "cdp" && call[2].startsWith("Input."));
const unstamped = ({ timestamp: _timestamp, ...params }) => params;

test("the declared CDP press and release leave the interaction epoch unchanged", async () => {
  const f = await setup();
  new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent).listen();
  const epoch = (await f.fresh()).interaction_epoch;
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (...args) => {
    const result = await send(...args);
    if (args[1] === "Emulation.setFocusEmulationEnabled") {
      f.chrome.tabs.onActivated.emit({ tabId: 2, windowId: 3 });
      f.chrome.windows.onFocusChanged.emit(3);
      f.chrome.input(2, { type: "focus" });
    }
    if (args[1] === "Input.dispatchMouseEvent") {
      const types = args[2].type === "mousePressed" ? ["pointerdown", "mousedown"] : ["pointerup", "mouseup", "click"];
      for (const type of types) f.chrome.inputFromCommand(2, args[2], { type, clientX: 10, clientY: 20, button: 0 });
    }
    return result;
  };
  const plan = f.input(epoch);
  plan.commands.unshift({ method: "Emulation.setFocusEmulationEnabled", params: { enabled: true } });
  const result = await f.run(plan);
  assert.equal(result.interaction_epoch, epoch);
  assert.equal(await f.epochs.sample(2), epoch);
  assert.deepEqual(inputs(f.chrome).map(call => unstamped(call[3])), [press.params, release.params]);
});

test("clicks before attach and at detach count even when their observations arrive later", async () => {
  const f = await setup();
  let now = 5;
  f.chrome.now = () => now;
  const epoch = (await f.fresh()).interaction_epoch;
  now = 10;
  f.chrome.input(2, { type: "click" });
  now = 20;
  const state = await f.agent.prepare(route, f.cdp([read]), 50);
  f.chrome.input(2, { type: "click" });
  now = 25;
  f.chrome.input(2, { type: "click" });
  now = 30;
  await f.agent.finish(state);
  // An attachment alone never discounts input. Sampling sees every click,
  // including the two recorded while the debugger was attached.
  f.chrome.input(2, { type: "click" });
  assert.equal(await f.epochs.sample(2), epoch + 4);
  now = 31;
  f.chrome.input(2, { type: "keydown" });
  f.chrome.input(2, { type: "wheel" });
  assert.equal(await f.epochs.sample(2), epoch + 6);
});

test("membership refusal before a press dispatches no input or cleanup release", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const state = await f.agent.prepare(route, f.input(epoch), 50);
  f.chrome.tabData.get(2).groupId = -1;
  await assert.rejects(f.agent.execute(state), { reason: "tab_not_in_agent_group" });
  await f.agent.finish(state);
  assert.equal(inputs(f.chrome).length, 0);
  assert.equal(state.input, false);
});

test("a failed cleanup release still detaches and reports unconfirmed input", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (...args) => {
    if (args[2].type === "mouseReleased") throw new Error("release failed");
    const result = await send(...args);
    if (args[2].type === "mousePressed") f.epochs.bump(2);
    return result;
  };
  await assert.rejects(f.run(f.input(epoch)), { reason: "input_release_unconfirmed", detail: { input_dispatched: true } });
  assert.equal(f.agent.active.size, 0);
  assert.equal(f.chrome.calls.filter(call => call[0] === "detach").length, 2);
});

test("a release Chrome rejects stays owed and cleanup sends only that release", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const send = f.chrome.debugger.sendCommand;
  let releases = 0;
  f.chrome.debugger.sendCommand = async (...args) => {
    // Chrome refuses the planned release before delivering it.
    if (args[2].type === "mouseReleased" && releases++ === 0) throw new Error("release rejected");
    return send(...args);
  };
  await f.run(f.input(epoch));
  assert.deepEqual(inputs(f.chrome).map(call => unstamped(call[3])), [press.params, release.params]);
  assert.equal(releases, 2);
});

test("a key-down refused before its key-up is released before detach and nothing is typed", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const keyDown = { method: "Input.dispatchKeyEvent", params: { type: "keyDown", key: "End", code: "End", windowsVirtualKeyCode: 35 } };
  const keyUp = { method: "Input.dispatchKeyEvent", params: { type: "keyUp", key: "End", code: "End", windowsVirtualKeyCode: 35 } };
  const insert = { method: "Input.insertText", params: { text: "42" } };
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (...args) => {
    const result = await send(...args);
    // The person touches the page between the key-down and its key-up.
    if (args[2]?.type === "keyDown") f.epochs.bump(2);
    return result;
  };
  const start = f.chrome.calls.length;
  await assert.rejects(
    f.run({ ...f.cdp([keyDown, keyUp, insert]), interaction_epoch: epoch }),
    error => error.detail.input_dispatched === true,
  );
  const sent = f.chrome.calls.slice(start).filter(call => call[0] === "detach" || call[0] === "cdp" && call[2].startsWith("Input."));
  assert.deepEqual(sent.map(call => call[0] === "detach" ? "detach" : call[3].type ?? call[2]), ["keyDown", "keyUp", "detach"]);
  assert.deepEqual(unstamped(sent[1][3]), keyUp.params);
});

test("group membership is rechecked before attachment", async () => {
  const f = await setup();
  f.chrome.calls.length = 0;
  f.chrome.tabData.get(2).groupId = -1;
  await assert.rejects(f.run(f.cdp([read])), { reason: "tab_not_in_agent_group" });
  assert.equal(f.chrome.calls.some(call => call[0] === "attach"), false);
  assert.equal(f.chrome.calls.some(call => call[0] === "cdp"), false);
});

test("outside tabs are invisible and raw tab ids cannot be driven", async () => {
  const f = await setup();
  const status = await f.run({ version: 2, action: "status" });
  assert.deepEqual(status, { tabs: [{ tab: f.record.handle, claimed: true, handed: true, interaction_epoch: 0 }], connection_epoch: 50 });
  await assert.rejects(f.run({ ...f.cdp([read]), tab: "1" }), { reason: "unknown_tab" });
  assert.equal(f.chrome.calls.some(call => call[0] === "get" && call[1] === 1), false);
});

test("claims and status remain route bound", async () => {
  const f = await setup();
  const other = { channel: 9, epoch: 4 };
  assert.deepEqual((await f.run({ version: 2, action: "status" }, other)).tabs, []);
  await assert.rejects(f.run({ version: 2, action: "claim_tab", tab: f.record.handle }, other), { reason: "tab_claimed_by_other_route" });
  await assert.rejects(f.run(f.cdp([read]), other), { reason: "tab_not_claimed" });
});

test("status checks each tab's membership once and still withholds other routes' claims", async () => {
  const f = await setup();
  const handles = {};
  for (const id of [3, 4, 5]) {
    f.chrome.tabData.set(id, { id, windowId: 3, groupId: -1, active: false });
    handles[id] = (await f.tabs.join(id, "handed")).handle;
  }
  f.agent.claims.set(3, "9:4");
  f.chrome.calls.length = 0;
  const status = await f.run({ version: 2, action: "status" });
  const gets = f.chrome.calls.filter(call => call[0] === "get").map(call => call[1]);
  assert.deepEqual(gets.sort(), [2, 3, 4, 5], "one membership read per tab");
  assert.deepEqual(status.tabs.map(tab => tab.tab), [f.record.handle, handles[4], handles[5]]);
  assert.equal(status.tabs.some(tab => tab.tab === handles[3]), false);
  assert.equal(status.tabs.some(tab => "tabId" in tab), false, "Chrome tab ids stay inside the extension");
});

test("status names only the host of each tab's page", async () => {
  const f = await setup();
  const addresses = {
    3: "https://person:secret@github.com/private/repo?q=token#part",
    4: "http://localhost:3000/admin",
    5: "about:blank",
    6: "chrome://settings/passwords",
    7: "file:///Users/person/tax.pdf",
    8: "https://bücher.example:443/",
  };
  const handles = {};
  for (const [id, url] of Object.entries(addresses)) {
    f.chrome.tabData.set(+id, { id: +id, windowId: 3, groupId: -1, active: false, url, title: "Private title" });
    handles[id] = (await f.tabs.join(+id, "handed")).handle;
  }
  const opened = await f.run({ version: 2, action: "open_tab", url: "https://docs.example:8443/start" });
  const { tabs } = await f.run({ version: 2, action: "status" });
  const site = handle => tabs.find(tab => tab.tab === handle).site;
  assert.deepEqual(Object.keys(addresses).map(id => site(handles[id])), ["github.com", "localhost:3000", null, null, null, "xn--bcher-kva.example"]);
  assert.equal(site(opened.tab), "docs.example:8443");
  assert.doesNotMatch(JSON.stringify(tabs), /person|secret|private|token|part|admin|passwords|tax|title|start|\//i);
});

test("status leaves the site out when Chrome withholds the address", async () => {
  const f = await setup();
  // The person closed this site to the extension, so tabs.get gives no address
  // although the frame list names a web page.
  assert.equal((await f.chrome.webNavigation.getAllFrames({ tabId: 2 }))[0].url, "https://example.com/");
  const row = { tab: f.record.handle, claimed: true, handed: true, interaction_epoch: 0 };
  assert.deepEqual((await f.run({ version: 2, action: "status" })).tabs, [row]);
  const frames = f.chrome.webNavigation.getAllFrames;
  f.chrome.webNavigation.getAllFrames = async () => { throw new Error("No tab with id: 2."); };
  assert.deepEqual((await f.run({ version: 2, action: "status" })).tabs, [row]);
  f.chrome.webNavigation.getAllFrames = frames;
  f.chrome.tabData.get(2).url = "https://example.com/";
  assert.deepEqual((await f.run({ version: 2, action: "status" })).tabs, [{ ...row, site: "example.com" }]);
});

test("group withdrawal after a press sends only its matching cleanup release", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (...args) => {
    const result = await send(...args);
    if (args[1] === press.method) f.chrome.tabData.get(2).groupId = -1;
    return result;
  };
  await assert.rejects(f.run(f.input(epoch)));
  assert.deepEqual(inputs(f.chrome).map(call => unstamped(call[3])), [press.params, release.params]);
  assert.ok(f.chrome.calls.some(call => call[0] === "detach"));
  assert.equal(f.agent.baselines.has(2), false);
});

test("withdrawal during a read returns no page content", async () => {
  const f = await setup();
  f.chrome.debugger.sendCommand = async () => { f.chrome.tabData.get(2).groupId = -1; return { secret: "not returned" }; };
  await assert.rejects(f.fresh());
  assert.ok(f.chrome.calls.some(call => call[0] === "detach"));
});

test("detached human input refuses until a fresh read and refused input does not rebase", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  f.chrome.input(2, { type: "click" });
  await assert.rejects(f.run(f.input(epoch)), { reason: "interaction_epoch_changed" });
  assert.equal(inputs(f.chrome).length, 0);
  await assert.rejects(f.run(f.input(epoch)), { reason: "interaction_epoch_changed" });
  const fresh = await f.fresh();
  await f.run(f.input(fresh.interaction_epoch));
  assert.equal(inputs(f.chrome).length, 2);
});

test("a person's click before attach refuses before the press and sends no input", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const attach = f.chrome.debugger.attach;
  f.chrome.debugger.attach = async (...args) => { f.chrome.input(2, { type: "click" }); await attach(...args); };
  await assert.rejects(f.run(f.input(epoch)), { reason: "interaction_epoch_changed" });
  assert.equal(inputs(f.chrome).length, 0);
});

test("epoch refusal after a press sends only its matching cleanup release", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (...args) => { const result = await send(...args); if (args[2].type === "mousePressed") f.epochs.bump(2); return result; };
  const plan = f.input(epoch);
  plan.commands.push({ method: "Input.insertText", params: { text: "must not run" } });
  const state = await f.agent.prepare(route, plan, 50);
  await assert.rejects(f.agent.execute(state), { reason: "interaction_epoch_changed" });
  assert.equal(state.input, true);
  await f.agent.finish(state);
  assert.deepEqual(inputs(f.chrome).map(call => unstamped(call[3])), [press.params, release.params]);
});

test("declared text input on the focused element does not interrupt a typing plan", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const send = f.chrome.debugger.sendCommand;
  const target = {};
  f.chrome.sentinels.get("2:0").focus(target);
  f.chrome.debugger.sendCommand = async (...args) => {
    const result = await send(...args);
    if (args[1] === "Input.dispatchKeyEvent" && args[2].type === "char") {
      f.chrome.inputFromCommand(2, args[2], { type: "keypress", target });
      for (const type of ["beforeinput", "input"]) f.chrome.input(2, { type, target, inputType: "insertText" });
    }
    return result;
  };
  const type = { method: "Input.dispatchKeyEvent", params: { type: "char", text: "x" } };
  const result = await f.run({ ...f.cdp([type, type]), interaction_epoch: epoch });
  assert.equal(result.interaction_epoch, epoch);
  assert.equal(inputs(f.chrome).length, 2);
});

test("restart clears baselines even when interaction epoch happens to match", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  await f.agent.disconnect();
  f.agent.connect(51);
  const tab = await f.tabs.join(2, "handed");
  await f.run({ version: 2, action: "claim_tab", tab: tab.handle });
  await assert.rejects(f.run({ ...f.input(epoch), tab: tab.handle }), { reason: "fresh_read_required" });
  assert.equal(inputs(f.chrome).length, 0);
});

test("disconnect keeps handed tabs grouped and unclaimed for reconnect", async () => {
  const f = await setup();
  const handle = f.record.handle;
  const state = await f.agent.prepare(route, f.cdp([read]), 50);
  assert.equal(state.attached, true);
  const detaches = () => f.chrome.calls.filter(call => call[0] === "detach").length;
  const before = detaches();
  await f.agent.disconnect();
  assert.equal(state.attached, false);
  assert.ok(detaches() > before);
  assert.equal(f.agent.claims.size, 0);
  assert.equal(f.tabs.tabs.get(2)?.handle, handle);
  assert.equal(f.tabs.tabs.get(2)?.kind, "handed");
  assert.equal(f.chrome.tabData.get(2).groupId, f.tabs.groups.latest().id);
  f.agent.connect(51);
  const status = await f.run({ version: 2, action: "status" });
  assert.deepEqual(status.tabs, [{ tab: handle, claimed: false, handed: true, interaction_epoch: 0 }]);
  const claimed = await f.run({ version: 2, action: "claim_tab", tab: handle });
  assert.equal(claimed.tab, handle);
  assert.equal((await f.run({ version: 2, action: "status" })).tabs[0].claimed, true);
  await f.tabs.toggle(2);
  assert.equal(f.chrome.tabData.get(2).groupId, -1);
  assert.equal(f.tabs.tabs.has(2), false);
  assert.equal(f.agent.claims.has(2), false);
});

test("goodbye keeps handed tabs grouped for a new route and takes out the tabs it opened", async () => {
  const f = await setup();
  const handle = f.record.handle;
  const opened = await f.run({ version: 2, action: "open_tab" });
  const openedId = (await f.tabs.resolve(opened.tab)).tabId;
  const state = await f.agent.prepare(route, f.cdp([read]), 50);
  assert.equal(state.attached, true);
  const detaches = () => f.chrome.calls.filter(call => call[0] === "detach").length;
  const before = detaches();
  await f.agent.goodbye(route);
  assert.equal(state.attached, false);
  assert.ok(detaches() > before);
  assert.equal(f.agent.claims.size, 0);
  assert.equal(f.tabs.tabs.get(2)?.handle, handle);
  assert.equal(f.tabs.tabs.get(2)?.kind, "handed");
  assert.equal(f.chrome.tabData.get(2).groupId, f.tabs.groups.latest().id);
  assert.equal(f.chrome.tabData.get(openedId).groupId, -1);
  assert.equal(f.tabs.tabs.has(openedId), false);
  const other = { channel: 9, epoch: 4 };
  assert.deepEqual((await f.run({ version: 2, action: "status" }, other)).tabs,
    [{ tab: handle, claimed: false, handed: true, interaction_epoch: 0 }]);
  assert.equal((await f.run({ version: 2, action: "claim_tab", tab: handle }, other)).tab, handle);
  assert.equal((await f.run({ version: 2, action: "status" }, other)).tabs[0].claimed, true);
});

test("missing frame coverage cannot establish an input baseline", async () => {
  const f = await setup();
  f.chrome.webNavigation.getAllFrames = async () => [{ frameId: 0 }, { frameId: 5 }];
  const inject = f.chrome.scripting.executeScript;
  f.chrome.scripting.executeScript = options => options.target.frameIds?.includes(5) ? Promise.reject(new Error("The frame was removed.")) : inject(options);
  await f.fresh();
  assert.equal(f.agent.baselines.has(2), false);
  await assert.rejects(f.run(f.input(f.epochs.record(2).epoch)), { reason: "observer_unavailable" });
});

test("all focus target and arbitrary runtime escape hatches refuse before attach", async () => {
  const f = await setup();
  f.chrome.calls.length = 0;
  for (const method of ["Browser.close", "Browser.setDownloadBehavior", "Target.createTarget", "Target.attachToTarget", "Target.activateTarget", "Page.bringToFront", "Runtime.evaluate", "Runtime.callFunctionOn"]) {
    await assert.rejects(f.run(f.cdp([{ method, params: {} }])), { reason: "unsupported_cdp_method" });
  }
  assert.equal(f.chrome.calls.some(call => call[0] === "attach"), false);
});

test("CDP errors stop at the first error and the debugger always detaches", async () => {
  const f = await setup();
  f.chrome.debugger.sendCommand = async () => { throw Object.assign(new Error("private Chrome error"), { code: -32123 }); };
  const result = await f.run(f.cdp([read, read]));
  assert.deepEqual(result.results, [{ error: { code: -32123, message: "Chrome debugger command failed", cause: "other" } }]);
  assert.ok(f.chrome.calls.some(call => call[0] === "detach"));
});

test("Chrome's CDP error code and fixed message are relayed without its data", async () => {
  const f = await setup();
  // chrome.debugger.sendCommand rejects with the CDP error object serialized as the message.
  const cdp = JSON.stringify({ code: -32000, message: "DOM agent hasn't been enabled", data: "extra detail" });
  f.chrome.debugger.sendCommand = async () => { throw new Error(cdp); };
  const result = await f.run(f.cdp([read, read]));
  assert.deepEqual(result.results, [{ error: { code: -32000, message: "DOM agent hasn't been enabled", cause: "other" } }]);
  for (const message of ["x".repeat(201), "line one\nline two"]) {
    f.chrome.debugger.sendCommand = async () => { throw new Error(JSON.stringify({ code: -32000, message })); };
    const replaced = await f.run(f.cdp([read]));
    assert.deepEqual(replaced.results, [{ error: { code: -32000, message: "Chrome debugger command failed", cause: "other" } }]);
  }
});

test("result references resolve within one attachment without arbitrary JavaScript", async () => {
  const f = await setup();
  let calls = 0;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    assert.equal(method, "DOM.resolveNode");
    if (calls++ === 0) return { node: { backendNodeId: 42 } };
    assert.equal(params.backendNodeId, 42);
    return { object: { objectId: "opaque-object" } };
  };
  const result = await f.run(f.cdp([
    { method: "DOM.resolveNode", params: { backendNodeId: 1 } },
    { method: "DOM.resolveNode", params: { backendNodeId: { $result: 0, path: ["node", "backendNodeId"] } } },
  ]));
  assert.equal(result.results.length, 2);
});

test("a cancelled in-flight press has only a matching cleanup release", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const pause = deferred();
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = (...args) => args[2].type === "mousePressed" ? pause.promise : send(...args);
  const state = await f.agent.prepare(route, f.input(epoch), 50);
  const running = f.agent.execute(state);
  await new Promise(resolve => setImmediate(resolve));
  await f.agent.cancel(state);
  pause.resolve({});
  await assert.rejects(running, { reason: "cancelled" });
  await f.agent.finish(state);
  assert.equal(state.input, true);
  assert.deepEqual(inputs(f.chrome).map(call => unstamped(call[3])), [release.params]);
  assert.equal(f.chrome.calls.filter(call => call[0] === "detach").length, 2);
});

test("close leaves every tab alive and takes handed and opened tabs out of the group", async () => {
  const f = await setup();
  const opened = await f.run({ version: 2, action: "open_tab" });
  await f.run({ version: 2, action: "close" });
  assert.equal(f.chrome.tabData.has(1), true);
  assert.equal(f.chrome.tabData.has(2), true);
  assert.equal(f.chrome.tabData.get(2).groupId, -1);
  assert.equal([...f.chrome.tabData.values()].find(tab => tab.id >= 10).groupId, -1);
  await assert.rejects(f.tabs.resolve(opened.tab), { reason: "unknown_tab" });
});


test("trusted input during an attached snapshot invalidates the read and cannot rebase input", async () => {
  const f = await setup();
  const original = await f.fresh();
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (...args) => {
    const result = await send(...args);
    f.chrome.input(2, { type: "click" });
    return result;
  };
  await assert.rejects(f.fresh(), { reason: "interaction_epoch_changed" });
  assert.equal(f.agent.baselines.get(2).epoch, original.interaction_epoch);
  await assert.rejects(f.run(f.input(original.interaction_epoch)), { reason: "interaction_epoch_changed" });
  assert.equal(inputs(f.chrome).length, 0);
});

test("agent document changes lose continuity without pretending to be human input", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  f.chrome.observations.delete("2:0");
  f.chrome.sentinels.delete("2:0");
  f.chrome.tabData.get(2).documentId = "new-document";
  await f.epochs.committed(2, 0, "new-document");
  await assert.rejects(f.run(f.input(epoch)), { reason: "observer_unavailable" });
  assert.equal(f.epochs.record(2).epoch, epoch);
  assert.equal(inputs(f.chrome).length, 0);
  await f.fresh();
  await f.run(f.input(epoch));
  assert.equal(inputs(f.chrome).length, 2);
});

test("cancelled background creation never leaks a new route claim", async () => {
  const f = await setup();
  const pause = deferred();
  const create = f.chrome.tabs.create;
  f.chrome.tabs.create = async options => { await pause.promise; return create(options); };
  const state = await f.agent.prepare(route, { version: 2, action: "open_tab" }, 50);
  const running = f.agent.execute(state);
  await new Promise(resolve => setImmediate(resolve));
  await f.agent.cancel(state);
  pause.resolve();
  await assert.rejects(running, { reason: "cancelled" });
  await f.agent.finish(state);
  assert.deepEqual([...f.agent.claims.keys()], [2]);
});
