import assert from "node:assert/strict";
import { test } from "node:test";
import { deferred } from "./fake-chrome.mjs";
import { press, release, setup, turn } from "./harness.mjs";

const focus = { method: "Emulation.setFocusEmulationEnabled", params: { enabled: true } };
const key = type => ({ method: "Input.dispatchKeyEvent", params: { type, key: "Escape" } });
const input = f => f.chrome.calls.filter(call => call[0] === "cdp" && call[2].startsWith("Input."));

test("focus-only preparation awaits a frame and does not claim input", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const frame = deferred();
  const send = f.chrome.debugger.sendCommand;
  const wait = [];
  f.chrome.debugger.sendCommand = (target, method, params) => {
    if (method === "Page.createIsolatedWorld") return Promise.resolve({ executionContextId: 55 });
    if (method !== "Runtime.evaluate") return send(target, method, params);
    wait.push(params);
    return frame.promise;
  };
  let settled = false;
  const pending = f.run({ ...f.cdp([focus]), interaction_epoch: epoch }).finally(() => { settled = true; });
  await turn();
  try {
    assert.equal(wait.length, 1);
    assert.equal(wait[0].contextId, 55);
    assert.equal(wait[0].awaitPromise, true);
    assert.equal(settled, false);
  } finally {
    frame.resolve({ result: { value: true } });
    await pending;
  }
  assert.equal(input(f).length, 0);
});

test("frame preparation times out with a remedy and no dispatched pointer", { timeout: 3000 }, async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = (target, method, params) => {
    if (method === "Page.createIsolatedWorld") return Promise.resolve({ executionContextId: 55 });
    if (method === "Runtime.evaluate") return new Promise(() => {});
    return send(target, method, params);
  };
  await assert.rejects(f.run({ ...f.cdp([focus]), interaction_epoch: epoch }), error => {
    assert.equal(error.reason, "viewport_not_ready");
    assert.match(error.detail.remedy, /has not drawn/i);
    assert.notEqual(error.detail.input_dispatched, true);
    return true;
  });
  assert.equal(input(f).length, 0);
});

test("actuation refuses an unpainted document for pointer and keyboard without waiting again", async () => {
  for (const commands of [[press, release], [key("keyDown"), key("keyUp")]]) {
    const f = await setup();
    const epoch = (await f.fresh()).interaction_epoch;
    const send = f.chrome.debugger.sendCommand;
    f.chrome.debugger.sendCommand = async (target, method, params) => {
      if (method === "Page.createIsolatedWorld") return { executionContextId: 55 };
      if (method !== "Runtime.evaluate") return send(target, method, params);
      assert.equal(params.awaitPromise, false);
      return { result: { value: false } };
    };
    await assert.rejects(f.run({ ...f.cdp([focus, ...commands]), interaction_epoch: epoch }), { reason: "viewport_not_ready" });
    assert.equal(input(f).length, 0);
  }
});

test("person input during the paint wait still invalidates the plan", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const waiting = deferred();
  const paint = deferred();
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = (target, method, params) => {
    if (method !== "Runtime.evaluate") return send(target, method, params);
    waiting.resolve();
    return paint.promise;
  };
  const pending = f.run({ ...f.cdp([focus]), interaction_epoch: epoch });
  const refused = assert.rejects(pending, { reason: "interaction_epoch_changed" });
  await Promise.race([waiting.promise, refused]);
  f.chrome.input(2, { type: "keydown" });
  paint.resolve({ result: { value: true } });
  await refused;
  assert.equal(input(f).length, 0);
});

test("a paint observation from a replaced loader cannot authorize input", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const send = f.chrome.debugger.sendCommand;
  let replacement = false;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    const reply = await send(target, method, params);
    if (method === "Runtime.evaluate") replacement = true;
    if (replacement && method === "Page.getFrameTree") reply.frameTree.frame.loaderId = "replacement";
    return reply;
  };
  await assert.rejects(f.run(f.input(epoch)), { reason: "frame_stale" });
  assert.equal(input(f).length, 0);
});
