import assert from "node:assert/strict";
import { test } from "node:test";
import { validatePlan } from "../agent.mjs";
import { expectedInput } from "../input-frame.mjs";
import { guardPolicy, route, setup } from "./harness.mjs";
import { sentinel } from "./sentinel-fixture.mjs";

const point = { clientX: 10, clientY: 20, button: 0 };
const expectedPoint = { x: 10, y: 20, button: 0 };

function marked(expectations) {
  const s = sentinel();
  const wallStamp = (Date.now() - 30000) / 1000;
  const documentId = s.send("sample").documentId;
  const field = { localName: "textarea" };
  s.focus(field);
  const mark = (id, fields) => s.send("mark", { mark: id, documentId, timestamp: wallStamp, focus: "keydown", expectations: fields });
  mark("one", expectations);
  const record = (type, fields) => s.event({ type, isTrusted: true, target: field, ...fields });
  const stamped = (type, fields) => record(type, { timeStamp: s.eventTimestamp(wallStamp), ...fields });
  const tags = () => s.send("sample").interactions.map(event => event.agent);
  return { s, record, stamped, mark, tags };
}

test("a person's same-point wheel between acknowledgement and send changes the epoch", async () => {
  const f = await setup();
  // Sample the renderer's history after dispatch rather than delivering the
  // notification before the worker has registered the mark.
  const epoch = (await f.fresh()).interaction_epoch;
  const send = f.chrome.tabs.sendMessage;
  let observed = false;
  f.chrome.tabs.sendMessage = async (...args) => {
    const reply = await send(...args);
    if (args[1].operation === "mark" && !observed) {
      observed = true;
      f.chrome.input(2, { type: "wheel", ...point });
    }
    return reply;
  };
  const wheel = { method: "Input.dispatchMouseEvent", params: { type: "mouseWheel", x: 10, y: 20, deltaY: 10 } };
  await assert.rejects(f.run({ ...f.cdp([wheel]), interaction_epoch: epoch }), { reason: "interaction_epoch_changed" });
  assert.equal(await f.epochs.sample(2), epoch + 1);
});

test("stamp tolerance includes two milliseconds but rejects a wider error", () => {
  const { record, stamped, tags } = marked([{ kind: "wheel", x: 10, y: 20 }, { kind: "pointerdown", ...expectedPoint }]);
  const anchor = stamped("wheel", point);
  record("pointerdown", { ...point, timeStamp: anchor.timeStamp + 2.5 });
  record("pointerdown", { ...point, timeStamp: anchor.timeStamp + 2 });
  assert.deepEqual(tags(), ["one", undefined, "one"]);
});

function wheelMark(s, timestamp, fields) {
  return s.send("mark", { documentId: s.send("sample").documentId, timestamp, mark: "wheel",
    expectations: [{ kind: "wheel", x: 10, y: 20 }], ...fields });
}

test("the Windows window credits a stamp 20 ms off, but not a person's event at the same point", () => {
  for (const [label, fields, credited] of [
    ["Windows", { stampWindowMs: 32 }, true], ["other platforms", { stampWindowMs: 2 }, false],
    ["missing", {}, false], ["too wide", { stampWindowMs: 33 }, false],
    ["too narrow", { stampWindowMs: 1 }, false], ["infinite", { stampWindowMs: Infinity }, false],
    ["not a number", { stampWindowMs: NaN }, false], ["string", { stampWindowMs: "32" }, false],
  ]) {
    const s = sentinel();
    const timestamp = (Date.now() - 1500) / 1000;
    assert.equal(wheelMark(s, timestamp, fields).stampAccepted, true, label);
    s.event({ type: "wheel", isTrusted: true, ...point });
    s.event({ type: "wheel", isTrusted: true, ...point, timeStamp: s.eventTimestamp(timestamp) + 20 });
    s.event({ type: "wheel", isTrusted: true, ...point, timeStamp: s.eventTimestamp(timestamp) + 1.5 });
    assert.deepEqual(s.send("sample").interactions.map(row => row.agent),
      credited ? [undefined, "wheel", undefined] : [undefined, undefined, "wheel"], label);
  }
});

test("Windows stamps 65 ms apart credit each own event without reusing the previous mark", () => {
  const s = sentinel();
  const wall = Date.now() - 1500;
  const mark = (id, delta) => wheelMark(s, (wall + delta) / 1000, { mark: id, stampWindowMs: 32 });
  const event = (delta, error) => s.event({ type: "wheel", isTrusted: true, ...point,
    timeStamp: s.eventTimestamp((wall + delta) / 1000) + error });
  assert.equal(mark("first", 0).stampAccepted, true);
  event(0, 20);
  assert.equal(mark("overlap", 64).stampAccepted, false);
  assert.equal(mark("next", 65).stampAccepted, true);
  event(0, 31);
  event(65, -20);
  assert.deepEqual(s.send("sample").interactions.map(row => row.agent), ["first", undefined, "next"]);
});

test("the sentinel admits a stamp at 1000 ms but rejects an exact match under that floor", t => {
  const wall = 1_800_000_000_000;
  t.mock.method(Date, "now", () => wall);
  const results = [500, 999, 1000].map(backdateMs => {
    const s = sentinel();
    const timestamp = (wall - backdateMs) / 1000;
    const { documentId } = s.send("sample");
    const ack = s.send("mark", { documentId, mark: "boundary", timestamp, expectations: [{ kind: "wheel", x: 10, y: 20 }] });
    s.event({ type: "wheel", isTrusted: true, ...point, timeStamp: s.eventTimestamp(timestamp) });
    const { interactions } = s.send("sample");
    return { backdateMs, attribution: interactions.map(event => event.agent), stampAccepted: ack.stampAccepted };
  });
  assert.deepEqual(results, [
    { backdateMs: 500, attribution: [undefined], stampAccepted: false },
    { backdateMs: 999, attribution: [undefined], stampAccepted: false },
    { backdateMs: 1000, attribution: ["boundary"], stampAccepted: true },
  ]);
});

test("a stamp cannot be consumed twice by the same kind or replayed in a new mark", () => {
  const expectations = [{ kind: "wheel", x: 10, y: 20 }];
  const { mark, stamped, tags } = marked(expectations);
  stamped("wheel", point);
  stamped("wheel", point);
  mark("two", expectations);
  stamped("wheel", point);
  assert.deepEqual(tags(), ["one", undefined, undefined]);
});

const typing = [
  { kind: "keydown", code: "Backspace" },
  { kind: "beforeinput", target: "focus", anchor: "keydown", inputTypes: ["deleteContentBackward"] },
  { kind: "input", target: "focus", anchor: "keydown", inputTypes: ["deleteContentBackward"], requiresBeforeInput: true },
];

test("a page-cancelled stamped keydown cannot anchor a person's edit before the clear", () => {
  const { record, stamped, tags } = marked(typing);
  const keydown = stamped("keydown", { code: "Backspace", defaultPrevented: false });
  keydown.defaultPrevented = true;
  record("beforeinput", { inputType: "deleteContentBackward" });
  record("input", { inputType: "deleteContentBackward" });
  assert.deepEqual(tags(), ["one", undefined, undefined]);
});

test("a page-cancelled beforeinput cannot anchor a person's input before the clear", () => {
  const { record, stamped, tags } = marked(typing);
  stamped("keydown", { code: "Backspace" });
  const beforeinput = record("beforeinput", { inputType: "deleteContentBackward", defaultPrevented: false });
  beforeinput.defaultPrevented = true;
  record("input", { inputType: "deleteContentBackward" });
  assert.deepEqual(tags(), ["one", "one", undefined]);
});

const editKey = command => ({ method: "Input.dispatchKeyEvent", params: { type: "rawKeyDown", key: "Unidentified", commands: [command] } });

test("only the exact guarded neutral editor key and release shapes are accepted", () => {
  const scope = command => ({ ...command, frame_id: "frame", session_id: "root", loader_id: "loader" });
  const keyup = { method: "Input.dispatchKeyEvent", params: { type: "keyUp", key: "Unidentified" } };
  const plan = (keydown, release = keyup) => ({
    version: 2, tab: "test", action: "cdp", interaction_epoch: 0, observer_continuity: 0,
    navigation_guard: guardPolicy({ settle: { ms: 0, quiet_ms: 1 } }),
    commands: [scope({ ...keydown, params: { ...keydown.params, focusBackendNodeId: 7 } }), scope(release)],
  });
  for (const command of ["insertTab", "insertLineBreak"]) assert.doesNotThrow(() => validatePlan(plan(editKey(command))));
  assert.throws(() => validatePlan(plan(editKey("selectAll"))), { reason: "invalid_command" });
  assert.throws(() => validatePlan(plan({ ...editKey("insertTab"), params: { ...editKey("insertTab").params, code: "Tab" } })), { reason: "invalid_command" });
  assert.throws(() => validatePlan(plan(editKey("insertTab"), { ...keyup, params: { ...keyup.params, commands: ["insertTab"] } })), { reason: "invalid_command" });
});

test("a stamped neutral editor key can anchor only its declared edit", () => {
  const tab = { inputType: "insertText", data: "\t" };
  for (const [caseName, edit, cancelled, expected] of [
    ["exact tab", tab, false, "one"], ["other data", { ...tab, data: "a" }, false, undefined],
    ["wrong target", { ...tab, target: { localName: "textarea" } }, false, undefined],
    ["paste", { ...tab, inputType: "insertFromPaste" }, false, undefined], ["cancelled", tab, true, undefined],
  ]) {
    const { record, stamped, tags } = marked(expectedInput(editKey("insertTab")).expectations);
    stamped("keydown", { key: "Unidentified" }).defaultPrevented = cancelled;
    record("input", edit);
    record("input", tab);
    assert.deepEqual(tags(), ["one", expected, undefined], caseName);
  }
  const line = { inputType: "insertLineBreak" };
  for (const beforeinput of [true, false]) {
    const { record, stamped, tags } = marked(expectedInput(editKey("insertLineBreak")).expectations);
    stamped("keydown", { key: "Unidentified" });
    if (beforeinput) record("beforeinput", line);
    record("input", line);
    assert.deepEqual(tags(), beforeinput ? ["one", "one", "one"] : ["one", undefined]);
  }
});

test("a person's insertText stops the plan even inside a cancelled editing task", async () => {
  for (const cancelled of ["keydown", "beforeinput"]) {
    const f = await setup();
    const epoch = (await f.fresh()).interaction_epoch;
    const target = { localName: "textarea" };
    f.chrome.sentinels.get("2:0").focus(target);
    const send = f.chrome.debugger.sendCommand;
    f.chrome.debugger.sendCommand = async (debuggerTarget, method, params) => {
      const reply = await send(debuggerTarget, method, params);
      if (method !== "Input.dispatchKeyEvent") return reply;
      if (params.type === "keyUp") {
        f.chrome.inputFromCommand(2, params, { type: "keyup", code: params.code, target });
        return reply;
      }
      const down = f.chrome.inputFromCommand(2, params, { type: "keydown", code: "Backspace", target });
      if (cancelled === "keydown") down.defaultPrevented = true;
      else f.chrome.input(2, { type: "beforeinput", inputType: "deleteContentBackward", target }).defaultPrevented = true;
      for (const type of ["beforeinput", "input"]) f.chrome.input(2, { type, inputType: "insertText", target });
      return reply;
    };
    const commands = ["keyDown", "keyUp"].map(type => ({ method: "Input.dispatchKeyEvent", params: { type, code: "Backspace" } }));
    await assert.rejects(f.run({ ...f.cdp(commands), interaction_epoch: epoch }), { reason: "interaction_epoch_changed" }, cancelled);
    const { interactions } = f.chrome.sentinels.get("2:0").send("sample");
    assert.ok(interactions[0].agent, "the worker's stamped keydown matched");
    const edits = interactions.filter(event => event.kind === "beforeinput" || event.kind === "input");
    assert.equal(edits.length, cancelled === "keydown" ? 2 : 3);
    assert.deepEqual(edits.slice(-2).map(event => event.agent), [undefined, undefined], cancelled);
    // An owed keyup after the epoch changes may be counted as well.
    assert.ok(await f.epochs.sample(2) >= epoch + 2, cancelled);
  }
});

test("a person's paste is not attributed after the agent's own edit", () => {
  const { record, stamped, tags } = marked(typing);
  stamped("keydown", { code: "Backspace" });
  record("beforeinput", { inputType: "deleteContentBackward" });
  record("input", { inputType: "deleteContentBackward" });
  record("input", { inputType: "insertFromPaste" });
  assert.deepEqual(tags(), ["one", "one", "one", undefined]);
});

test("an identically placed double click without an attributed stamped click counts", () => {
  const { record, tags } = marked([{ kind: "click", ...expectedPoint }, { kind: "dblclick", ...expectedPoint, anchor: "click" }]);
  record("click", point);
  record("dblclick", point);
  assert.deepEqual(tags(), [undefined, undefined]);
});

test("a derived edit after a MessageChannel task or an intervening event counts", () => {
  for (const interrupt of [({ s }) => s.nextTask(), ({ record }) => record("wheel", point)]) {
    const probe = marked(typing);
    probe.stamped("keydown", { code: "Backspace" });
    interrupt(probe);
    probe.record("beforeinput", { inputType: "deleteContentBackward" });
    probe.record("input", { inputType: "deleteContentBackward" });
    assert.deepEqual(probe.tags().slice(-2), [undefined, undefined]);
  }
});

async function youngFrame(documentAgeMs, { fixedSampleAge, person } = {}) {
  const f = await setup({ documentAgeMs: fixedSampleAge === undefined ? documentAgeMs : 1000 });
  if (fixedSampleAge !== undefined) {
    const send = f.chrome.tabs.sendMessage;
    f.chrome.tabs.sendMessage = async (...args) => {
      const reply = await send(...args);
      return args[1].operation === "sample" ? { ...reply, age: fixedSampleAge } : reply;
    };
  }
  const waits = [];
  const stamps = [];
  const wait = f.agent.wait.bind(f.agent);
  f.agent.wait = async (state, delay) => {
    waits.push({ delay, sent: stamps.length });
    return wait(state, delay);
  };
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    const reply = await send(target, method, params);
    if (method === "Input.dispatchMouseEvent") {
      stamps.push({ stamp: params.timestamp * 1000, sentAt: Date.now() });
      const kinds = params.type === "mouseWheel" ? ["wheel"] : params.type === "mousePressed" ? ["pointerdown", "mousedown"] : ["pointerup", "mouseup", "click"];
      for (const type of kinds) {
        if (person) f.chrome.input(2, { type, ...point });
        else f.chrome.inputFromCommand(2, params, { type, ...point });
      }
    }
    return reply;
  };
  const epoch = (await f.fresh()).interaction_epoch;
  return { f, epoch, waits, stamps };
}

test("a two-second frame attributes a press with about 1.8 seconds of backdate", async () => {
  const { f, epoch, waits, stamps } = await youngFrame(2000);
  assert.equal((await f.run(f.input(epoch))).interaction_epoch, epoch);
  assert.deepEqual(waits, []);
  const backdate = stamps[0].sentAt - stamps[0].stamp;
  assert.ok(backdate >= 1800 && backdate < 2000, backdate);
  assert.ok(stamps[1].stamp - stamps[0].stamp >= 4.999);
});

test("Windows waits for stamp spacing and finishes 200 characters on a two-second page", async t => {
  let wall = 1_800_000_000_000;
  t.mock.method(Date, "now", () => wall);
  const f = await setup({ documentAgeMs: 2000, os: "win", wallFractionMs: -30 });
  const epoch = (await f.fresh()).interaction_epoch;
  const target = { localName: "textarea" };
  const observer = f.chrome.sentinels.get("2:0");
  observer.focus(target);
  const stamps = [];
  const waits = [];
  f.agent.wait = async (_, delay) => {
    waits.push(stamps.length);
    wall += delay;
  };
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (targetId, method, params) => {
    const reply = await send(targetId, method, params);
    if (method === "Input.dispatchKeyEvent") {
      stamps.push(Math.round(params.timestamp * 1000));
      f.chrome.inputFromCommand(2, params, { type: "keypress", target, timeStamp: observer.eventTimestamp(params.timestamp) + 20 });
      for (const type of ["beforeinput", "input"]) f.chrome.input(2, { type, target, inputType: "insertText" });
    }
    return reply;
  };
  const char = { method: "Input.dispatchKeyEvent", params: { type: "char", text: "x" } };
  const result = await f.run({ ...f.cdp(Array(200).fill(char)), interaction_epoch: epoch });
  assert.equal(result.interaction_epoch, epoch);
  assert.equal(stamps.length, 200);
  assert.ok(waits[0] > 0 && waits[0] < stamps.length, "the fast batch must reach and wait at the floor");
  assert.ok(stamps.every((stamp, i) => i === 0 || stamp - stamps[i - 1] === 65));
  assert.ok(wall - 1_800_000_000_000 < 30_000, "pacing fits inside the reply deadline");
  assert.equal(f.chrome.calls.filter(([name]) => name === "platformInfo").length, 1);
});

test("Windows keeps different frames and unmarked cleanup releases apart", async t => {
  t.mock.method(Date, "now", () => 1_800_000_000_000);
  const { epochs, fresh } = await setup({ os: "win" });
  await fresh();
  const record = epochs.record(2);
  record.documents.set(1, record.documents.get(0));
  const { stamp } = await epochs.inputStamp(2, 0);
  epochs.recentInputStamps.set(stamp, performance.now());
  assert.equal((await epochs.inputStamp(2, 1)).stamp - stamp, 65);
  const firstCleanup = await epochs.cleanupTimestamp(2, 0);
  const secondCleanup = await epochs.cleanupTimestamp(2, 1);
  assert.equal(Math.round((firstCleanup - secondCleanup) * 1000), 65);
});

test("a half-second frame waits and samples its age again before an attributable press", async () => {
  const { f, epoch, waits, stamps } = await youngFrame(500);
  assert.equal((await f.run(f.input(epoch))).interaction_epoch, epoch);
  assert.equal(waits[0].sent, 0);
  assert.ok(waits[0].delay > 600 && waits[0].delay <= 700, waits[0].delay);
  assert.ok(stamps[0].sentAt - stamps[0].stamp >= 1000);
});

test("1.19 seconds cannot send before the deadline, but 1.2 seconds permits the 1 second floor", async () => {
  const { f, epoch, stamps } = await youngFrame(1190, { fixedSampleAge: 1190 });
  const state = await f.agent.prepare(route, f.input(epoch), 50);
  const waitForStamp = f.agent.waitForInputStamp.bind(f.agent);
  f.agent.waitForInputStamp = (state, frameId) => {
    state.replyDeadline = performance.now() + 250;
    return waitForStamp(state, frameId);
  };
  try {
    await assert.rejects(f.agent.execute(state), { reason: "observer_unavailable" });
    assert.equal(state.input, false);
    assert.deepEqual(stamps, []);
  } finally { await f.agent.finish(state); }
  const atFloor = await youngFrame(1200, { fixedSampleAge: 1200 });
  const proposal = await atFloor.f.epochs.inputStamp(2, 0);
  assert.equal(proposal.sentAt - proposal.stamp, 1000);
  assert.equal(proposal.delay, 0);
});

test("current-time input in a young frame and zero timestamps are not discounted", async () => {
  const { f, epoch } = await youngFrame(2000, { person: true });
  const wheel = { method: "Input.dispatchMouseEvent", params: { type: "mouseWheel", x: 10, y: 20, deltaY: 10 } };
  await assert.rejects(f.run({ ...f.cdp([wheel]), interaction_epoch: epoch }), { reason: "interaction_epoch_changed" });
  assert.equal(await f.epochs.sample(2), epoch + 1);
  const zero = marked([{ kind: "wheel", x: 10, y: 20 }]);
  zero.record("wheel", { ...point, timeStamp: 0 });
  assert.deepEqual(zero.tags(), [undefined]);
});
