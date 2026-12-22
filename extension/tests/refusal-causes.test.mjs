import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { CDP_CAUSES, cdpCause } from "../cdp-cause.mjs";
import { Refusal } from "../errors.mjs";
import { BrowserEvents } from "../events.mjs";
import { NativeBridge } from "../native.mjs";
import { deferred } from "./fake-chrome.mjs";
import { guardPolicy, read, route, setup, turn } from "./harness.mjs";

const cdp = message => new Error(JSON.stringify({ code: -32000, message }));

test("Chrome's known debugger answers map to fixed words", () => {
  for (const [error, cause] of [
    [cdp("Could not find node with given id"), "element_gone"],
    [cdp("No node with given id found"), "element_gone"],
    [cdp("Node with given id does not belong to the document"), "element_gone"],
    [cdp("Node is detached from document"), "element_gone"],
    [cdp("Could not compute content quads."), "element_hidden"],
    [cdp("Node does not have a layout object"), "element_hidden"],
    [cdp("Element is not focusable"), "element_not_focusable"],
    [cdp("Frame with the given id was not found."), "frame_gone"],
    [cdp("No frame for given id found"), "frame_gone"],
    [cdp("Execution context was destroyed."), "page_loading"],
    [cdp("Cannot find context with specified id"), "page_loading"],
    [cdp("Inspected target navigated or closed"), "page_loading"],
    [cdp("Not attached to an active page"), "page_loading"],
    [cdp("Session with given id not found."), "debugger_detached"],
    [new Error("Debugger is not attached to the tab with id: 7."), "debugger_detached"],
    [new Error("Detached while handling command."), "debugger_detached"],
    [new Error("No tab with given id 7."), "tab_closed"],
    [new Error("The tab was closed."), "tab_closed"],
    [new Refusal("cancel_deadline"), "time_limit"],
    [new Refusal("frame_stale"), "other"],
    [cdp("DOM agent hasn't been enabled"), "other"],
    [new Error("something new"), "other"],
    [undefined, "other"],
  ]) assert.equal(cdpCause(error), cause, String(error));
});

test("page text inside a Chrome answer doesn't pass for a known cause", () => {
  assert.equal(cdpCause(cdp('Uncaught Error: "Element is not focusable" at https://private.example/')), "other");
});

test("cerebellum knows every cause word the extension can send", () => {
  const rust = readFileSync(new URL("../../crates/cerebellum/src/tool_result/refusal_text.rs", import.meta.url), "utf8");
  const words = name => [...rust.match(new RegExp(`const ${name}:[^=]*= &\\[([\\s\\S]*?)\\n\\];`))[1].matchAll(/^\s*\(\s*"([a-z_]+)"/gm)].map(match => match[1]).sort();
  assert.deepEqual(words("CDP_CAUSES"), [...CDP_CAUSES].sort());
  const sources = ["agent", "events"].map(name => readFileSync(new URL(`../${name}.mjs`, import.meta.url), "utf8")).join("\n");
  const sent = new Set([...sources.matchAll(/(?:cancelCause \?\?= [^;]*|noteStop\([^)]*)/g)].flatMap(([text]) => [...text.matchAll(/"([a-z]+(?:_[a-z]+)+)"/g)].map(match => match[1])).filter(word => word !== "canceled_by_user"));
  assert.deepEqual([...sent].sort(), words("CANCEL_CAUSES"));
});

test("a navigation guard that Chrome refuses names the cause of its first failure", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    if (method === "Fetch.enable") throw cdp("Not attached to an active page");
    return send(target, method, params);
  };
  await assert.rejects(f.run({ ...f.input(epoch), navigation_guard: guardPolicy() }), error => {
    assert.equal(error.reason, "cdp_error");
    assert.deepEqual(error.detail, { cdp_cause: "page_loading" });
    return true;
  });
});

async function listening() {
  const f = await setup();
  new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent).listen();
  return f;
}

for (const [name, stop, cause] of [
  ["the tab is closed", f => f.chrome.tabs.onRemoved.emit(2, { windowId: 3 }), "tab_closed"],
  ["Chrome detaches first and then reports the tab closed", f => {
    f.chrome.debugger.onDetach.emit({ tabId: 2 }, "target_closed");
    f.chrome.tabs.onRemoved.emit(2, { windowId: 3 });
  }, "tab_closed"],
  ["Chrome gives the tab a new id", f => f.chrome.tabs.onReplaced.emit(4, 2), "tab_replaced"],
  ["the person ends debugging in Chrome's bar", f => f.chrome.debugger.onDetach.emit({ tabId: 2 }, "canceled_by_user"), "debugging_ended_by_person"],
  ["Chrome detaches by itself", f => f.chrome.debugger.onDetach.emit({ tabId: 2 }, "target_closed"), "debugger_detached"],
  ["the tab leaves the group", f => f.agent.withdraw(2, f.record), "tab_left_group"],
]) test(`a stopped action says why: ${name}`, async () => {
  const f = await listening();
  const answer = deferred();
  const send = f.chrome.debugger.sendCommand;
  let asked;
  const reading = new Promise(resolve => { asked = resolve; });
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    if (method !== read.method) return send(target, method, params);
    asked();
    return answer.promise;
  };
  const running = f.run(f.cdp([read]));
  await reading;
  stop(f);
  answer.resolve({ nodes: [] });
  await assert.rejects(running, error => {
    assert.equal(error.reason, "cancelled");
    assert.deepEqual(error.detail, { cancel_cause: cause });
    return true;
  });
});

test("a Chrome failure outside a plan step reaches cerebellum as a word, not as Chrome's text", async () => {
  const f = await setup();
  const bridge = new NativeBridge(f.chrome, f.agent);
  bridge.connect();
  const port = f.chrome.ports.at(-1);
  port.onMessage.emit({ type: "host_accepted", protocol: 1, epoch: 50 });
  const claim = await f.agent.prepare(route, { version: 2, action: "claim_tab", tab: f.record.handle }, 50);
  await f.agent.execute(claim);
  await f.agent.finish(claim);
  f.chrome.debugger.sendCommand = async () => { throw new Error("Debugger is not attached to the tab with id: 2 at https://private.example/"); };
  const send = (id, body) => port.onMessage.emit({ type: "relay", message: { id, epoch: 50, body } });
  send(1, { type: "attach", route, command: f.cdp([{ method: "Page.getFrameTree", params: {} }]) });
  while (!port.sent.some(frame => frame.message.body.type === "attached")) await turn();
  send(1, { type: "dispatch" });
  while (!port.sent.some(frame => frame.message.body.type === "refused")) await turn();
  const { reason } = port.sent.find(frame => frame.message.body.type === "refused").message.body;
  assert.deepEqual({ ...JSON.parse(reason), extension_revision: undefined }, { reason: "extension_error", cdp_cause: "debugger_detached", extension_revision: undefined });
  assert.doesNotMatch(reason, /private/);
});
