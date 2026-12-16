import assert from "node:assert/strict";
import { test } from "node:test";
import { BrowserEvents } from "../events.mjs";
import { setup, turn } from "./harness.mjs";

// Let each message spend time in both directions. The observer stamps the
// sample between them, on a clock that need not agree with the worker's.
async function clocks(offset, outward = 0.3, back = 0.3) {
  const f = await setup();
  const time = { worker: 100, offset, outward, back };
  f.epochs.now = () => time.worker;
  f.chrome.now = () => time.worker + time.offset;
  const send = f.chrome.tabs.sendMessage;
  f.chrome.tabs.sendMessage = async (...args) => {
    time.worker += time.outward;
    const sample = await send(...args);
    time.worker += time.back;
    return sample;
  };
  return { ...f, time };
}

test("Chrome's own press reaches the ordinary release when the frame clock runs behind", async () => {
  const f = await clocks(-1.1);
  new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent).listen();
  const epoch = (await f.fresh()).interaction_epoch;
  const dispatch = f.chrome.debugger.sendCommand;
  const sent = [];
  f.chrome.debugger.sendCommand = async (...args) => {
    const reply = await dispatch(...args);
    if (args[1] !== "Input.dispatchMouseEvent") return reply;
    const type = args[2].type;
    sent.push(type);
    f.time.worker += 1;
    // The frame dates its sample 0.8 ms before the request and its
    // pointerdown 0.1 ms before dispatch, despite receiving both later.
    for (const kind of type === "mousePressed" ? ["pointerdown", "mousedown"] : ["pointerup", "mouseup", "click"]) {
      f.chrome.input(2, { type: kind });
      f.time.worker += 0.1;
    }
    return reply;
  };
  const reply = await f.run(f.input(epoch));
  assert.deepEqual(sent, ["mousePressed", "mouseReleased"]);
  assert.equal(reply.interaction_epoch, epoch);
  await turn();
  assert.equal(await f.epochs.sample(2), epoch);
});

test("a delayed click outside either edge still counts when the other clock puts it inside", async () => {
  for (const before of [true, false]) {
    const f = await clocks(before ? 12 : -12);
    const epoch = await f.epochs.sample(2);
    if (before) f.chrome.input(2, { type: "click" });
    f.time.worker += 1;
    const action = f.epochs.beginAction(2);
    f.time.worker += 30;
    f.epochs.endAction(action);
    if (!before) f.chrome.input(2, { type: "click" });
    f.time.worker += 30;
    await assert.rejects(f.epochs.check(2, epoch), { reason: "interaction_epoch_changed" });
    assert.equal(f.epochs.record(2).epoch, epoch + 1);
  }
});

test("an uncertain edge belongs to the person, even with no measured offset", async () => {
  for (const delta of [0, 0.1, 0.9]) {
    const f = await clocks(0, 0.8, 0.8);
    const epoch = await f.epochs.sample(2);
    const action = f.epochs.beginAction(2);
    f.time.worker += delta;
    f.chrome.input(2, { type: "keydown" });
    f.time.worker += 10;
    f.epochs.endAction(action);
    assert.equal(await f.epochs.sample(2), epoch + 1);
  }
});

test("each frame needs its own offset and a delayed report can use earlier precise evidence", async () => {
  const f = await clocks(15);
  const frames = f.chrome.webNavigation.getAllFrames;
  f.chrome.webNavigation.getAllFrames = async args => [...await frames(args), { frameId: 7 }];
  await f.chrome.scripting.executeScript({ target: { tabId: 2, frameIds: [7] } });
  const send = f.chrome.tabs.sendMessage;
  f.chrome.tabs.sendMessage = (...args) => {
    f.time.offset = args[2].frameId === 7 ? -15 : 15;
    return send(...args);
  };
  const epoch = await f.epochs.sample(2);
  const action = f.epochs.beginAction(2);
  f.time.worker += 2;
  f.time.offset = 15;
  f.chrome.input(2, { type: "click" });
  f.time.offset = -15;
  f.chrome.input(2, { type: "click" }, 7);
  f.time.worker += 2;
  f.epochs.endAction(action);
  f.time.outward = f.time.back = 10;
  assert.equal(await f.epochs.sample(2), epoch);
  assert.equal(f.epochs.record(2).actions.length, 0);
  f.chrome.input(2, { type: "click" }, 7);
  assert.equal(await f.epochs.sample(2), epoch + 1);
  assert.equal(f.epochs.record(2).cause, "input.click.subframe");
});

test("disjoint clock evidence forgets the old interval and cannot discount pending events", async () => {
  const f = await clocks(0);
  const epoch = await f.epochs.sample(2);
  const action = f.epochs.beginAction(2);
  f.time.worker += 5;
  f.time.offset = 2;
  f.chrome.input(2, { type: "keydown" });
  assert.equal(await f.epochs.sample(2), epoch + 1);
  f.time.worker += 5;
  f.chrome.input(2, { type: "keyup" });
  await turn();
  assert.equal(await f.epochs.sample(2), epoch + 2);
  f.epochs.endAction(action);
});

test("restoring the same document from the back-forward cache ends the previous observation", async () => {
  const f = await clocks(10);
  const epoch = await f.epochs.sample(2);
  const continuity = f.epochs.record(2).continuity;
  const observer = f.chrome.sentinels.get("2:0");
  const first = observer.send("sample").documentId;
  observer.event({ type: "pageshow", isTrusted: true, persisted: false });
  assert.equal(observer.send("sample").documentId, first);
  observer.event({ type: "pageshow", isTrusted: true, persisted: true });
  assert.notEqual(observer.send("sample").documentId, first);
  await assert.rejects(f.epochs.check(2, epoch, continuity), { reason: "observer_unavailable" });
});
