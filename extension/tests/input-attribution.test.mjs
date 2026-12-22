import assert from "node:assert/strict";
import { test } from "node:test";
import { runInNewContext } from "node:vm";
import { deferred } from "./fake-chrome.mjs";
import { guardPolicy, press, release, setup } from "./harness.mjs";
import { sentinel } from "./sentinel-fixture.mjs";
import { BrowserEvents } from "../events.mjs";

const calls = f => f.chrome.calls.filter(call => call[0] === "cdp" && call[2].startsWith("Input."));
const point = { clientX: 10, clientY: 20, button: 0 };
const clickPlan = (f, epoch, button, releaseX, clickCount) => ({ ...f.input(epoch), commands: [press, release].map(command => ({
  ...command, params: { ...command.params, x: command === release ? releaseX : command.params.x, button, clickCount },
})) });

async function mouse({ beforePress, pressPoint, onRelease, button = 0, sameTick = false, child = false, observe = true, releaseX = 10, clickCount = 1 } = {}) {
  const f = await setup();
  let time = 10;
  f.chrome.now = () => time;
  if (child) {
    const root = f.chrome.webNavigation.getAllFrames;
    f.chrome.webNavigation.getAllFrames = async params => [...await root(params), { frameId: 7, parentFrameId: 0, url: "https://child.example/", documentId: "child-doc" }];
    await f.epochs.install(2, 7);
  }
  if (observe) new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent).listen();
  const epoch = (await f.fresh()).interaction_epoch;
  time += 1;
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    const result = await send(target, method, params);
    if (method !== press.method) return result;
    if (!sameTick) time += 1;
    const seen = (type, fields) => f.chrome.inputFromCommand(2, params, { type, ...point, clientX: params.x, button, target: point, ...fields });
    if (params.type === "mousePressed") {
      beforePress?.(f, params);
      seen("pointerdown", pressPoint);
      seen("mousedown", pressPoint);
    } else {
      seen("pointerup");
      seen("mouseup");
      if (onRelease) onRelease(f);
      else if (button === 0) {
        seen("click");
        if (params.clickCount === 2) seen("dblclick");
      }
    }
    return result;
  };
  return { f, epoch, run: () => f.run(clickPlan(f, epoch, ["left", "middle", "right"][button], releaseX, clickCount)) };
}

test("a marked press matches one pixel away but a person's press two pixels away counts", async () => {
  for (const axis of ["clientX", "clientY"]) {
    const agent = await mouse({ pressPoint: { [axis]: point[axis] + 1 } });
    assert.equal((await agent.run()).interaction_epoch, agent.epoch, axis);

    // Deliver only the person's pointerdown and mousedown while the mark is
    // open. A second press could change the epoch even if the wrong one matched.
    const { f, epoch, run } = await mouse({ pressPoint: { [axis]: point[axis] + 2 } });
    await assert.rejects(run(), { reason: "interaction_epoch_changed" }, axis);
    assert.equal(await f.epochs.sample(2), epoch + 2, axis);
  }
});

test("an unmatched press at the marked start tick changes the epoch", async () => {
  const { f, epoch, run } = await mouse({ sameTick: true, beforePress: f => f.chrome.input(2, { type: "pointerdown", ...point, clientY: 40 }) });
  await assert.rejects(run(), { reason: "interaction_epoch_changed" });
  assert.ok(f.chrome.calls.some(call => call[0] === "sentinel" && call[2].operation === "mark"));
  assert.equal(await f.epochs.sample(2), epoch + 1);
});

test("the agent's press at the rounded clock edge does not change the epoch", async t => {
  // Hold notifications until sampling. Press, release and the end of the
  // guarded click land on the same sentinel tick.
  const { f, epoch } = await mouse({ sameTick: true, observe: false });
  t.after(() => f.agent.popupNavigationRules.active?.close());
  const plan = clickPlan(f, epoch, "left", 10, 1);
  plan.navigation_guard = guardPolicy({ settle: { ms: 0, quiet_ms: 1 } });
  assert.equal((await f.run(plan)).interaction_epoch, epoch);
});

test("a second identical event cannot consume the same expectation", async () => {
  const { f, epoch, run } = await mouse({ beforePress: (f, params) => f.chrome.inputFromCommand(2, params, { type: "pointerdown", ...point }) });
  await assert.rejects(run(), { reason: "interaction_epoch_changed" });
  assert.equal(await f.epochs.sample(2), epoch + 1);
});

test("the same point and button in another frame changes the epoch", async () => {
  const { f, epoch, run } = await mouse({ child: true, beforePress: (f, params) => f.chrome.inputFromCommand(2, params, { type: "pointerdown", ...point }, 7) });
  await assert.rejects(run(), { reason: "interaction_epoch_changed" });
  assert.equal(await f.epochs.sample(2), epoch + 1);
  assert.equal(f.epochs.record(2).cause, "input.pointerdown.subframe");
});

test("an event with a different mark id is not attributed to the agent", async () => {
  const { f, epoch, run } = await mouse({ observe: false });
  const send = f.chrome.tabs.sendMessage;
  f.chrome.tabs.sendMessage = async (...args) => {
    const reply = await send(...args);
    if (args[1].operation === "sample") {
      const event = reply.interactions.find(event => event.kind === "pointerdown");
      if (event) event.agent = "different-mark-id";
    }
    return reply;
  };
  await assert.rejects(run(), { reason: "interaction_epoch_changed" });
  assert.equal(f.epochs.record(2).epoch, epoch + 1);
});

test("a mark that does not acknowledge refuses before sending any CDP input", async () => {
  const { f, epoch, run } = await mouse();
  const send = f.chrome.tabs.sendMessage;
  const pending = deferred();
  f.chrome.tabs.sendMessage = (...args) => args[1].operation === "mark" ? pending.promise : send(...args);
  await assert.rejects(run(), error => error.reason === "observer_unavailable"
    && error.detail.observer_problem === "sample_timeout" && error.detail.input_dispatched === false);
  assert.deepEqual(calls(f), []);
  assert.equal(f.epochs.record(2).epoch, epoch);
});

test("a mark that finds no clean Date.now() tick refuses before sending any CDP input", async () => {
  // Without a millisecond tick to measure the wall-to-monotonic offset at,
  // the sentinel cannot predict the stamp and refuses it in its acknowledgement.
  const { f, epoch, run } = await mouse();
  f.chrome.sentinels.get("2:0").clocks.frozenWall = Date.now();
  await assert.rejects(run(), error => error.reason === "observer_unavailable"
    && error.detail.observer_problem === "sample_failed" && error.detail.input_dispatched === false);
  assert.deepEqual(calls(f), []);
  assert.equal(f.epochs.record(2).epoch, epoch);
});

// Freeze the page's Date.now() while the chosen marks are answered, so exactly
// those marks find no clean millisecond tick.
const missClock = (f, missed, during) => {
  const { clocks } = f.chrome.sentinels.get("2:0");
  const send = f.chrome.tabs.sendMessage;
  const seen = { marks: 0 };
  f.chrome.tabs.sendMessage = async (...args) => {
    if (args[1].operation !== "mark" || !missed.includes(++seen.marks)) return send(...args);
    clocks.frozenWall = Date.now();
    try { during?.(seen.marks); return await send(...args); }
    finally { delete clocks.frozenWall; }
  };
  return seen;
};

test("a mark that misses the clock twice is measured again and the click completes", async () => {
  // Marks 1 and 2 are the press's misses; 4 and 5 are the release's.
  const { f, epoch, run } = await mouse();
  const seen = missClock(f, [1, 2, 4, 5]);
  assert.equal((await run()).interaction_epoch, epoch);
  assert.deepEqual(calls(f).map(call => call[3].type), ["mousePressed", "mouseReleased"]);
  assert.equal(seen.marks, 6);
});

test("a third missed clock measurement refuses the release without attributing it", async () => {
  const { f, run } = await mouse();
  const seen = missClock(f, [2, 3, 4]);
  await assert.rejects(run(), error => error.reason === "observer_unavailable"
    && error.detail.observer_problem === "sample_failed" && error.detail.input_dispatched === true);
  // Only the owed cleanup release follows the press.
  assert.deepEqual(calls(f).map(call => call[3].type), ["mousePressed", "mouseReleased"]);
  assert.ok(seen.marks >= 4);
});

test("a person's input during a missed clock measurement stops the click before it is sent", async () => {
  const { f, epoch, run } = await mouse();
  missClock(f, [1], () => f.chrome.input(2, { type: "pointerdown", ...point }));
  await assert.rejects(run(), { reason: "interaction_epoch_changed" });
  assert.deepEqual(calls(f), []);
  assert.equal(f.epochs.record(2).epoch, epoch + 1);
});

test("an owed cleanup release with no acknowledgement is sent and its events count", async () => {
  const { f, epoch, run } = await mouse({ beforePress: f => f.epochs.bump(2) });
  const send = f.chrome.tabs.sendMessage;
  let marks = 0;
  f.chrome.tabs.sendMessage = (...args) => args[1].operation === "mark" && ++marks === 2 ? new Promise(() => {}) : send(...args);
  await assert.rejects(run(), error => error.reason === "interaction_epoch_changed" && error.detail.input_dispatched === true);
  assert.deepEqual(calls(f).map(call => call[3].type), ["mousePressed", "mouseReleased"]);
  assert.equal(marks, 2);
  assert.equal(await f.epochs.sample(2, "sample", true), epoch + 4);
});

test("a release that never clicks cannot absorb a person's click after close", async () => {
  const releaseX = 30;
  const { f, epoch, run } = await mouse({ releaseX, onRelease: () => {} });
  const send = f.chrome.tabs.sendMessage;
  let closes = 0;
  f.chrome.tabs.sendMessage = async (...args) => {
    const reply = await send(...args);
    if (args[1].operation === "close" && ++closes === 2) {
      f.chrome.inputFromCommand(2, calls(f).at(-1)[3], { type: "click", ...point, clientX: releaseX });
    }
    return reply;
  };
  await assert.rejects(run(), { reason: "interaction_epoch_changed" });
  assert.equal(await f.epochs.sample(2), epoch + 1);
});

test("double-click release declares dblclick as well as click", async () => {
  const { epoch, run } = await mouse({ clickCount: 2 });
  assert.equal((await run()).interaction_epoch, epoch);
});

test("a wheel mark consumes one wheel at the point, and cursor movement declares none", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    const reply = await send(target, method, params);
    if (method === press.method) {
      if (params.type === "mouseWheel") f.chrome.inputFromCommand(2, params, { type: "wheel", ...point });
      else f.chrome.input(2, { type: "mousemove", ...point });
    }
    return reply;
  };
  const commands = ["mouseMoved", "mouseWheel"].map(type => ({ method: press.method, params: { x: 10, y: 20, type } }));
  assert.equal((await f.run({ ...f.cdp(commands), interaction_epoch: epoch })).interaction_epoch, epoch);
  assert.deepEqual(f.chrome.calls.filter(call => call[0] === "sentinel" && call[2].operation === "mark").map(call => call[2].expectations), [[], [{ kind: "wheel", x: 10, y: 20 }]]);
});

test("a wheel mark matches one pixel away but a person's wheel two pixels away counts", async () => {
  for (const axis of ["clientX", "clientY"]) for (const distance of [1, 2]) {
    const f = await setup();
    const epoch = (await f.fresh()).interaction_epoch;
    const send = f.chrome.debugger.sendCommand;
    f.chrome.debugger.sendCommand = async (target, method, params) => {
      const reply = await send(target, method, params);
      if (method === press.method && params.type === "mouseWheel") {
        f.chrome.inputFromCommand(2, params, { type: "wheel", ...point, [axis]: point[axis] - distance });
      }
      return reply;
    };
    const commands = [{ method: press.method, params: { x: 10, y: 20, type: "mouseWheel", deltaX: 0, deltaY: 20 } }];
    const run = f.run({ ...f.cdp(commands), interaction_epoch: epoch });
    if (distance === 1) assert.equal((await run).interaction_epoch, epoch, axis);
    else {
      await assert.rejects(run, { reason: "interaction_epoch_changed" }, axis);
      assert.equal(await f.epochs.sample(2), epoch + 1, axis);
    }
  }
});

test("only the declared mouse button is matched", async () => {
  for (const button of [1, 2]) {
    const { epoch, run } = await mouse({ button });
    assert.equal((await run()).interaction_epoch, epoch);
  }
  const { f, epoch, run } = await mouse({ beforePress: (f, params) => f.chrome.inputFromCommand(2, params, { type: "pointerdown", ...point, button: 2 }) });
  await assert.rejects(run(), { reason: "interaction_epoch_changed" });
  assert.equal(await f.epochs.sample(2), epoch + 1);
});

const key = (type, code, params = {}) => ({ method: "Input.dispatchKeyEvent", params: { type, code, ...params } });
const insert = { method: "Input.insertText", params: { text: "agent text" } };

async function typing(commands, observed, { field = { localName: "textarea" }, beforeKeyup, keydownCode, stampedClicks = false, bound = false, keyupTimeStamp } = {}) {
  const f = await setup();
  new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent).listen();
  if (bound) {
    f.chrome.tabData.get(2).url = "https://example.com/";
    const list = f.chrome.webNavigation.getAllFrames;
    f.chrome.webNavigation.getAllFrames = async args => (await list(args)).map(frame => ({ ...frame, parentFrameId: -1 }));
  }
  const epoch = (await f.fresh()).interaction_epoch;
  f.chrome.sentinels.get("2:0").focus(field);
  class HTMLInputElement {}
  if (bound) {
    if (field.localName === "input") Object.setPrototypeOf(field, HTMLInputElement.prototype);
    Object.assign(field, {
      ownerDocument: { hasFocus: () => true }, getRootNode: () => ({ activeElement: field }),
      matches: selector => selector === ":disabled" && field.disabled === true, getAttribute: name => field[name] ?? null,
    });
    commands = commands.map(command => ({
      ...command, frame_id: "root", loader_id: "loader", session_id: "root",
      params: { ...command.params, ...(command.params.type === "keyDown" && { focusBackendNodeId: 31 }) },
    }));
  }
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    if (bound && method === "DOM.resolveNode") {
      assert.equal(params.backendNodeId, 31);
      return { object: { objectId: "bound-field" } };
    }
    if (bound && method === "Runtime.callFunctionOn") {
      assert.equal(params.objectId, "bound-field");
      const sample = runInNewContext(`(${params.functionDeclaration})`, { HTMLInputElement, getComputedStyle: () => field.style });
      return { result: { value: sample.call(field, ...(params.arguments ?? []).map(argument => argument.value)) } };
    }
    const result = await send(target, method, params);
    if (method.startsWith("Input.")) {
      const event = (type, fields) => {
        const event = { type, target: field, ...(type === "click" && { detail: 0 }), ...fields };
        if (["keydown", "keypress", "keyup"].includes(type) || type === "click" && stampedClicks) f.chrome.inputFromCommand(2, params, event);
        else f.chrome.input(2, event);
      };
      if (params.type === "keyDown" || params.type === "rawKeyDown") event("keydown", { code: keydownCode ?? params.code });
      if (params.type === "char" || params.type === "keyDown" && params.text) event("keypress", { code: params.code });
      if (params.type === "keyUp") {
        // keyupTimeStamp replaces the key-up's Chrome-converted stamp, for
        // example with a slightly different time or the renderer's current time.
        const observer = f.chrome.sentinels.get("2:0");
        const timeStamp = keyupTimeStamp?.(observer.eventTimestamp(params.timestamp), observer);
        event("keyup", { code: params.code, target: beforeKeyup ?? field, ...(timeStamp !== undefined && { timeStamp }) });
      }
      observed?.(params.type, event);
      if (beforeKeyup && params.type === "keyDown") f.chrome.sentinels.get("2:0").focus(beforeKeyup);
    }
    return result;
  };
  const navigation_guard = guardPolicy();
  return { f, epoch, run: () => f.run({ ...f.cdp(commands), interaction_epoch: epoch, ...(bound && { navigation_guard }) }) };
}

const textEvents = (event, inputType = "insertText") => { event("beforeinput", { inputType }); event("input", { inputType }); };

test("the declared key and its text events match", async () => {
  const commands = [key("keyDown", "KeyA", { text: "a" }), key("keyUp", "KeyA")];
  const { epoch, run } = await typing(commands, (type, event) => {
    if (type === "keyDown") textEvents(event);
  });
  assert.equal((await run()).interaction_epoch, epoch);
});

test("a person's different physical key during a marked keydown counts", async () => {
  const commands = [key("keyDown", "KeyA"), key("keyUp", "KeyA")];
  // The only observed keydown is the person's KeyB. A later KeyA must not
  // be able to account for the increment the test expects from KeyB.
  const { f, epoch, run } = await typing(commands, undefined, { keydownCode: "KeyB" });
  await assert.rejects(run(), { reason: "interaction_epoch_changed" });
  assert.equal(await f.epochs.sample(2), epoch + 1);
});

test("standalone char binds text events only to the focus at its stamped keypress", async () => {
  for (const person of [false, true]) {
    const { f, epoch, run } = await typing([key("char", "KeyA", { text: "a" })], (_, event) => {
      if (person) {
        const target = { localName: "input" };
        for (const kind of ["beforeinput", "input"]) event(kind, { inputType: "insertText", target });
      } else textEvents(event);
    });
    if (person) {
      await assert.rejects(run(), { reason: "interaction_epoch_changed" });
      assert.equal(await f.epochs.sample(2), epoch + 2);
    } else assert.equal((await run()).interaction_epoch, epoch);
  }
});

test("an unstamped insertText never discounts its editing events", async () => {
  const { f, epoch, run } = await typing([insert], (_, event) => textEvents(event));
  await assert.rejects(run(), { reason: "interaction_epoch_changed" });
  assert.equal(await f.epochs.sample(2), epoch + 2);
});

test("editing defaults on the element focused at keydown match only the reviewed keys", async () => {
  for (const [code, inputType] of [
    ["Backspace", "deleteContentBackward"], ["Delete", "deleteContentForward"], ["Enter", "insertLineBreak"],
  ]) {
    const { epoch, run } = await typing([key("keyDown", code), key("keyUp", code)], (type, event) => {
      if (type === "keyDown") textEvents(event, inputType);
    });
    assert.equal((await run()).interaction_epoch, epoch, code);
  }
  for (const code of ["Backspace", "ArrowDown", "KeyA", "Escape", "Tab"]) {
    const field = code === "ArrowDown" ? { localName: "input", type: "radio" } : { localName: "textarea" };
    const { f, epoch, run } = await typing([key("keyDown", code), key("keyUp", code)], (type, event) => {
      if (type === "keyDown") event("input", code === "Backspace" || code === "ArrowDown" ? { target: { ...field } } : {});
    }, { field });
    await assert.rejects(run(), { reason: "interaction_epoch_changed" }, code);
    assert.equal(await f.epochs.sample(2), epoch + 1);
  }
});

test("an unbound range or any non-range target cannot match a plain value edit", async () => {
  const other = [{ localName: "select" }, { localName: "textarea" }, { localName: "div", isContentEditable: true },
    ...["text", "number", "date", "datetime-local", "month", "week", "time"].map(type => ({ localName: "input", type }))];
  for (const [field, bound] of [[range(50), false], ...other.map(field => [field, true])]) {
    const { f, epoch, run } = await typing(valueKey("ArrowDown", 40), (type, event) => {
      if (type === "keyDown") event("input");
    }, { field, bound });
    await assert.rejects(run(), { reason: "interaction_epoch_changed" });
    assert.equal(await f.epochs.sample(2), epoch + 1);
  }
});

const valueKey = (code, windowsVirtualKeyCode) => [key("keyDown", code, { key: code, windowsVirtualKeyCode }), key("keyUp", code, { key: code, windowsVirtualKeyCode })];

const range = (valueAsNumber, style = { writingMode: "horizontal-tb", direction: "ltr", appearance: "auto" }) => ({
  localName: "input", type: "range", min: "0", max: "100", step: "1", list: null, valueAsNumber, style,
});

test("a person's plain input after End in a bound number field stops the plan", async () => {
  const { f, epoch, run } = await typing(valueKey("End", 35), (type, event) => {
    if (type === "keyDown") event("input");
  }, { field: { localName: "input", type: "number" }, bound: true });
  await assert.rejects(run(), { reason: "interaction_epoch_changed" });
  assert.equal(await f.epochs.sample(2), epoch + 1);
});

test("guarded ArrowDown can match the edit it makes in a default range", async () => {
  const field = range(50);
  const { epoch, run } = await typing(valueKey("ArrowDown", 40), (type, event) => {
    if (type !== "keyDown") return;
    field.valueAsNumber -= 1;
    event("input");
  }, { field, bound: true });
  assert.equal((await run()).interaction_epoch, epoch);
  assert.equal(field.valueAsNumber, 49);
});

test("a range already at its lower bound or without a reliable step leaves plain input unattributed", async () => {
  for (const field of [range(0), { ...range(50), step: "any" }, range(50, { writingMode: "vertical-rl" })]) {
    const { f, epoch, run } = await typing(valueKey("ArrowDown", 40), (type, event) => {
      if (type === "keyDown") event("input");
    }, { field, bound: true });
    await assert.rejects(run(), { reason: "interaction_epoch_changed" });
    assert.equal(await f.epochs.sample(2), epoch + 1);
  }
});

// Each case breaks exactly one condition of the ArrowDown decrement proof in an
// otherwise default range. The plan must then declare no range value slot, so
// the plain input that follows is counted as a person's and stops the plan.
const unprovenRanges = [
  ["a right-to-left range", range(50, { writingMode: "horizontal-tb", direction: "rtl", appearance: "auto" })],
  ["a range in a vertical writing mode", range(50, { writingMode: "vertical-lr", direction: "ltr", appearance: "auto" })],
  ["a range whose appearance is not auto", range(50, { writingMode: "horizontal-tb", direction: "ltr", appearance: "none" })],
  ["a range with a datalist", { ...range(50), list: {} }],
  ["a disabled range", { ...range(50), disabled: true }],
  ["a read-only range", { ...range(50), readOnly: true }],
  ["a range whose step is not one", { ...range(50), step: "2" }],
  ["a range with a fractional minimum", { ...range(50), min: "0.5" }],
  ["a range with a fractional maximum", { ...range(50), max: "99.5" }],
  ["a range whose minimum is not a plain decimal integer", { ...range(50), min: "0x10" }],
  ["a range whose maximum is not a plain decimal integer", { ...range(50), max: "1e2" }],
  ["a range with a fractional value", range(50.5)],
  ["a range whose minimum is beyond 32 bits", { ...range(50), min: "-2147483648" }],
  ["a range whose maximum is beyond 32 bits", { ...range(50), max: "2147483648" }],
  ["a range whose value is beyond 32 bits", { ...range(2147483648), max: "2147483648" }],
  ["a range whose value is at its minimum", { ...range(10), min: "10" }],
  ["a range whose value is above its maximum", range(101)],
];

for (const [name, field] of unprovenRanges) {
  test(`${name} declares no value slot, so plain input stops the plan`, async () => {
    const { f, epoch, run } = await typing(valueKey("ArrowDown", 40), (type, event) => {
      if (type === "keyDown") event("input");
    }, { field: { ...field }, bound: true });
    const send = f.chrome.tabs.sendMessage;
    const marks = [];
    f.chrome.tabs.sendMessage = async (...args) => {
      if (args[1].operation === "mark") marks.push(args[1].expectations);
      return send(...args);
    };
    await assert.rejects(run(), { reason: "interaction_epoch_changed" });
    assert.equal(await f.epochs.sample(2), epoch + 1);
    assert.ok(marks.length > 0, "the plan marked its input");
    assert.ok(marks.every(expectations => !expectations.some(event => event.target === "range")), "no range slot");
  });
}

test("a range that reaches its lower bound during acknowledgement loses its value slot before dispatch", async () => {
  const field = range(50);
  const { f, epoch, run } = await typing(valueKey("ArrowDown", 40), (type, event) => {
    if (type === "keyDown") event("input");
  }, { field, bound: true });
  const send = f.chrome.tabs.sendMessage;
  const declarations = [];
  f.chrome.tabs.sendMessage = async (...args) => {
    const reply = await send(...args);
    if (args[1].operation === "mark" && args[1].expectations.some(event => event.kind === "keydown")) {
      const offeredValueSlot = args[1].expectations.some(event => event.kind === "input");
      declarations.push(offeredValueSlot);
      if (offeredValueSlot) field.valueAsNumber = 0;
    }
    return reply;
  };
  await assert.rejects(run(), { reason: "interaction_epoch_changed" });
  assert.equal(await f.epochs.sample(2), epoch + 1);
  assert.deepEqual(declarations, [true, false]);
  assert.deepEqual(calls(f).map(call => call[3].type), ["keyDown", "keyUp"]);
});

test("Enter matches a focused button or exactly the default submit button, never a click in a formless field", async () => {
  const form = { getRootNode: () => ({ querySelectorAll: () => [first, second] }) };
  const first = { localName: "button", type: "submit", form, matches: () => false };
  const second = { localName: "button", type: "submit", form, matches: () => false };
  const field = { localName: "input", type: "text", form };
  const noForm = { localName: "input", type: "text" };
  for (const [focused, clicked, matches] of [[first, first, true], [field, first, true], [field, second, false], [noForm, noForm, false], [noForm, first, false]]) {
    const { epoch, run } = await typing([key("keyDown", "Enter", { text: "\r" }), key("keyUp", "Enter")], (type, event) => {
      if (type === "keyDown") event("click", { target: clicked });
    }, { field: focused });
    if (matches) assert.equal((await run()).interaction_epoch, epoch);
    else await assert.rejects(run(), { reason: "interaction_epoch_changed" });
  }
});

test("Space matches activation on its focused button, not other elements", async () => {
  const button = { localName: "button", type: "button" };
  const nextButton = { localName: "button", type: "button" };
  const checkbox = { localName: "input", type: "checkbox" };
  const other = { localName: "div" };
  for (const [phase, field, target, beforeKeyup, matches] of [
    ["keyDown", checkbox, checkbox, undefined, false], ["keyUp", checkbox, checkbox, undefined, true],
    ["keyUp", button, button, undefined, true], ["keyUp", button, button, nextButton, false],
    ["keyUp", other, other, undefined, false], ["keyDown", button, other, undefined, false],
  ]) {
    const { epoch, run } = await typing([key("keyDown", "Space"), key("keyUp", "Space")], (type, event) => {
      if (type !== phase) return;
      event("click", { target });
      if (target === checkbox) event("input", { target });
    }, { field, beforeKeyup });
    if (matches) assert.equal((await run()).interaction_epoch, epoch);
    else await assert.rejects(run(), { reason: "interaction_epoch_changed" });
  }
  const { f, epoch, run } = await typing([key("keyDown", "Space"), key("keyUp", "Space")], (type, event) => {
    if (type === "keyDown") event("input");
  }, { field: checkbox });
  await assert.rejects(run(), { reason: "interaction_epoch_changed" });
  assert.equal(await f.epochs.sample(2), epoch + 1);
});

test("stamped keyboard clicks still derive from Enter and Space anchors", async () => {
  for (const [phase, code, text, field] of [
    ["keyDown", "Enter", "\r", { localName: "button", type: "button" }],
    ["keyUp", "Space", " ", { localName: "button", type: "button" }],
    ["keyUp", "Space", " ", { localName: "input", type: "checkbox" }],
  ]) {
    const { epoch, run } = await typing([key("keyDown", code, { text }), key("keyUp", code)], (type, event) => {
      if (type !== phase) return;
      event("click");
      if (field.type === "checkbox") event("input");
    }, { field, stampedClicks: true });
    assert.equal((await run()).interaction_epoch, epoch, `${code} ${field.type}`);
  }
});

test("a detail-one click on the Enter target stops the plan even inside the stamped task", async () => {
  const field = { localName: "button", type: "button" };
  const { f, epoch, run } = await typing([key("keyDown", "Enter", { text: "\r" }), key("keyUp", "Enter")], (type, event) => {
    if (type === "keyDown") event("click", { detail: 1 });
  }, { field, stampedClicks: true });
  await assert.rejects(run(), { reason: "interaction_epoch_changed" });
  assert.equal(await f.epochs.sample(2), epoch + 1);
});

test("implicit Enter submission follows beforeinput directly, but not an intervening event", async () => {
  const form = { getRootNode: () => ({ querySelectorAll: () => [submit] }) };
  const submit = { localName: "button", type: "submit", form, matches: () => false };
  const field = { localName: "input", type: "text", form };
  for (const extra of [false, true]) {
    const { f, epoch, run } = await typing([key("keyDown", "Enter", { text: "\r" }), key("keyUp", "Enter")], (type, event) => {
      if (type !== "keyDown") return;
      event("beforeinput", { inputType: "insertLineBreak" });
      if (extra) event("wheel", point);
      event("click", { target: submit });
    }, { field, stampedClicks: true });
    if (!extra) {
      assert.equal((await run()).interaction_epoch, epoch);
    } else {
      await assert.rejects(run(), { reason: "interaction_epoch_changed" });
      const { interactions } = f.chrome.sentinels.get("2:0").send("sample");
      assert.ok(interactions.find(event => event.kind === "beforeinput")?.agent);
      assert.deepEqual(interactions.slice(3, 5).map(event => [event.kind, event.agent]), [["wheel", undefined], ["click", undefined]]);
    }
  }
});

test("an input after a matched implicit-submit click stops the plan", async () => {
  const form = { getRootNode: () => ({ querySelectorAll: () => [submit] }) };
  const submit = { localName: "button", type: "submit", form, matches: () => false };
  const field = { localName: "input", type: "text", form };
  const { f, epoch, run } = await typing([key("keyDown", "Enter", { text: "\r" }), key("keyUp", "Enter")], (type, event) => {
    if (type !== "keyDown") return;
    event("beforeinput", { inputType: "insertLineBreak" });
    event("click", { target: submit });
    event("input", { inputType: "insertLineBreak" });
  }, { field, stampedClicks: true });
  await assert.rejects(run(), { reason: "interaction_epoch_changed" });
  assert.equal(await f.epochs.sample(2), epoch + 1);
  const { interactions } = f.chrome.sentinels.get("2:0").send("sample");
  const derived = interactions.filter(event => ["beforeinput", "click", "input"].includes(event.kind));
  assert.deepEqual(derived.map(event => [event.kind, !!event.agent]), [["beforeinput", true], ["click", true], ["input", false]]);
});

// Implicit Enter in a form field, in the order Windows Chrome 159 delivered
// it: keydown, keypress, a line-break beforeinput and the default button's
// detail-0 click at the current time, all in the key-down task; then the
// key-up under its own mark.
function implicitEnter(options = {}, between) {
  const form = { getRootNode: () => ({ querySelectorAll: () => [submit] }) };
  const submit = { localName: "button", type: "submit", form, matches: () => false };
  const field = { localName: "input", type: "text", form };
  return typing([key("keyDown", "Enter", { text: "\r" }), key("keyUp", "Enter")], (type, event) => {
    if (type !== "keyDown") return;
    event("beforeinput", { inputType: "insertLineBreak" });
    event("click", { target: submit });
    between?.();
  }, { field, ...options });
}
const lastFive = f => f.chrome.sentinels.get("2:0").send("sample").interactions.slice(-5)
  .map(event => [event.kind, !!event.agent, event.miss, event.offsetTenthsMs]);
const attributed = kinds => kinds.map(kind => [kind, true, undefined, undefined]);

// Steps the wall clock that the worker reads (the host's Date.now()) and the
// page's sentinel sees together, as a system clock step or a sleep does for
// every process. The monotonic clocks keep running.
function systemWallClock(t) {
  const real = Date.now;
  let shift = 0;
  t.mock.method(Date, "now", () => real() + shift);
  return (f, ms) => { shift += ms; f.chrome.sentinels.get("2:0").stepWall(ms); };
}

test("implicit Enter's key-up still matches after the wall clock steps 50 ms between its marks", async t => {
  // A system wall clock step moves the wall clock but not the monotonic
  // clock. Chrome 152 and later convert each CDP stamp with the clocks as they
  // are at dispatch, so the key-up after the step lands at its stamp minus the
  // new wall-to-monotonic offset. The document's fixed time origin, which
  // revision 33 converted with, still carries the old offset and put the
  // key-up 50 ms outside the 2 ms window.
  const step = systemWallClock(t);
  const run = await implicitEnter({}, () => step(run.f, 50));
  assert.equal((await run.run()).interaction_epoch, run.epoch);
  assert.deepEqual(lastFive(run.f), attributed(["keydown", "keypress", "beforeinput", "click", "keyup"]));
});

test("the agent's stamped keys still match in a document that existed before a sleep", async t => {
  // A sleep pauses the monotonic clock while the wall clock keeps running.
  // Chrome 152 and later convert each stamp with the clocks after the sleep;
  // the document's time origin was fixed before it, so revision 33 missed
  // every stamped event in such a document by the length of the sleep.
  const step = systemWallClock(t);
  const run = await implicitEnter();
  step(run.f, 10 * 60_000);
  assert.equal((await run.run()).interaction_epoch, run.epoch);
  assert.deepEqual(lastFive(run.f), attributed(["keydown", "keypress", "beforeinput", "click", "keyup"]));
});

test("a key-up 3 ms off its stamp or at the current time still stops the plan, and names the missed rule", async t => {
  const previous = globalThis.__ckProbeReadDiagnostics;
  globalThis.__ckProbeReadDiagnostics = true;
  t.after(() => {
    if (previous === undefined) delete globalThis.__ckProbeReadDiagnostics;
    else globalThis.__ckProbeReadDiagnostics = previous;
  });
  const lines = [];
  t.mock.method(console, "info", line => lines.push(line));
  for (const [label, keyupTimeStamp, offset] of [
    ["3 ms late", stamped => stamped + 3, 30],
    ["3 ms early", stamped => stamped - 3, -30],
    ["current time", (_, observer) => observer.age, undefined],
  ]) {
    lines.length = 0;
    const { f, epoch, run } = await implicitEnter({ keyupTimeStamp });
    await assert.rejects(run(), { reason: "interaction_epoch_changed" }, label);
    assert.equal(await f.epochs.sample(2), epoch + 1, label);
    const [, , miss, offsetTenthsMs] = lastFive(f).at(-1);
    assert.equal(miss, "stamp", label);
    if (offset !== undefined) assert.equal(offsetTenthsMs, offset, label);
    else assert.ok(offsetTenthsMs > 10_000, label);
    const rows = lines.filter(line => line.includes("input_unattributed")).map(line => JSON.parse(line.slice(line.indexOf("{"))));
    assert.deepEqual(rows.map(row => [row.kind, row.miss, row.offsetTenthsMs, row.agentTagged]), [["keyup", "stamp", offsetTenthsMs, false]], label);
    const marks = f.chrome.calls.filter(call => call[0] === "sentinel" && call[2].operation === "mark");
    assert.ok(marks.length && marks.every(call => call[2].diagnostics === true), label);
  }
});

test("outside the probe, a key-up that misses its stamp still stops the plan but history keeps no miss code or offset", async t => {
  // A release worker never sets the probe's opt-in, so neither its marks nor
  // the sentinel's history can time the person's keys against the agent's.
  const previous = globalThis.__ckProbeReadDiagnostics;
  delete globalThis.__ckProbeReadDiagnostics;
  t.after(() => { if (previous !== undefined) globalThis.__ckProbeReadDiagnostics = previous; });
  const lines = [];
  t.mock.method(console, "info", line => lines.push(line));
  const { f, epoch, run } = await implicitEnter({ keyupTimeStamp: stamped => stamped + 3 });
  await assert.rejects(run(), { reason: "interaction_epoch_changed" });
  assert.equal(await f.epochs.sample(2), epoch + 1);
  assert.deepEqual(lastFive(f), [...attributed(["keydown", "keypress", "beforeinput", "click"]), ["keyup", false, undefined, undefined]]);
  const history = f.chrome.sentinels.get("2:0").send("sample").interactions;
  assert.ok(history.length && history.every(event => !("miss" in event) && !("offsetTenthsMs" in event)));
  const marks = f.chrome.calls.filter(call => call[0] === "sentinel" && call[2].operation === "mark");
  assert.ok(marks.length && marks.every(call => !("diagnostics" in call[2])));
  assert.deepEqual(lines.filter(line => line.includes("input_unattributed")), []);
});

test("the person's Tab between Space keydown and keyup changes the epoch", async () => {
  const field = { localName: "button", type: "button" };
  const next = { localName: "button", type: "button" };
  const { f, epoch, run } = await typing([key("keyDown", "Space"), key("keyUp", "Space")], (type, event) => {
    if (type === "keyDown") event("keydown", { code: "Tab" });
  }, { field, beforeKeyup: next });
  await assert.rejects(run(), { reason: "interaction_epoch_changed" });
  assert.equal(await f.epochs.sample(2), epoch + 1);
  assert.deepEqual(calls(f).map(call => call[3].type), ["keyDown", "keyUp"]);
});

const mark = (s, id, expectations, timestamp) => s.send("mark", { mark: id, documentId: "document-one", expectations, timestamp });
const earlier = () => (Date.now() - 30000) / 1000;

test("a lost close expires after one second and a new mark replaces the old one", t => {
  // The fixture adds host time to advance(). A pause between calls would
  // otherwise spend the last 10 ms before the pre-expiry event arrives.
  t.mock.method(Date, "now", () => 1_800_000_000_000);
  const s = sentinel();
  const timestamp = earlier();
  const event = (type, stamp) => s.event({ type, isTrusted: true, ...point, timeStamp: s.eventTimestamp(stamp) });
  const expected = kind => [{ kind, x: 10, y: 20, button: 0 }];
  mark(s, "old-mark", expected("pointerdown"), timestamp);
  mark(s, "new-mark", [...expected("mousedown"), ...expected("mouseup")], timestamp + 0.01);
  s.advance(990);
  event("pointerdown", timestamp);
  event("mousedown", timestamp + 0.01);
  s.advance(10);
  event("mouseup", timestamp + 0.01);
  assert.deepEqual(s.send("sample").interactions.map(event => event.agent), [undefined, "new-mark", undefined]);
});

test("the matching close drops every unconsumed expectation", () => {
  const s = sentinel();
  const timestamp = earlier();
  const expected = kind => ({ kind, x: 10, y: 20, button: 0 });
  const close = id => s.send("close", { mark: id, documentId: "document-one" });
  const event = type => s.event({ type, isTrusted: true, ...point, timeStamp: s.eventTimestamp(timestamp) });
  mark(s, "current", [expected("pointerup"), expected("mouseup")], timestamp);
  close("previous");
  event("pointerup");
  close("current");
  event("mouseup");
  assert.deepEqual(s.send("sample").interactions.map(event => event.agent), ["current", undefined]);
});

test("history and notifications contain no expected code, point, button, or element reference", () => {
  // Outside the probe, an unattributed event carries only its sequence,
  // observation time and kind. A mark sent with the probe's diagnostics
  // opt-in adds a closed miss code and, when the mark has a stamp, the
  // event's offset from that stamp in tenths of a millisecond.
  const misses = ["no_mark", "undeclared", "fields", "stamp", "derived", "no_anchor"];
  const scan = (observations, diagnostics) => {
    for (const { interactions } of observations) for (const event of interactions) {
      const keys = Object.keys(event).sort();
      if (event.agent) assert.deepEqual(keys, ["agent", "at", "kind", "sequence"]);
      else if (!diagnostics) assert.deepEqual(keys, ["at", "kind", "sequence"]);
      else {
        assert.deepEqual(keys.filter(key => key !== "offsetTenthsMs"), ["at", "kind", "miss", "sequence"]);
        assert.ok(misses.includes(event.miss));
        if ("offsetTenthsMs" in event) assert.ok(Number.isSafeInteger(event.offsetTenthsMs));
      }
    }
  };
  assert.throws(() => scan([{ interactions: [{ sequence: 1, at: 0, kind: "keydown", agent: "one", code: "KeyA" }] }], true), assert.AssertionError);
  assert.throws(() => scan([{ interactions: [{ sequence: 1, at: 0, kind: "keydown", miss: "KeyA" }] }], true), assert.AssertionError);
  assert.throws(() => scan([{ interactions: [{ sequence: 1, at: 0, kind: "keydown", miss: "stamp" }] }], false), assert.AssertionError);
  for (const diagnostics of [false, true]) {
    const s = sentinel();
    const timestamp = earlier();
    const timeStamp = s.eventTimestamp(timestamp);
    s.send("mark", { mark: "one", documentId: "document-one", timestamp, ...(diagnostics && { diagnostics }),
      expectations: [{ kind: "keydown", code: "KeyA" }, { kind: "pointerdown", x: 10, y: 20, button: 0 }] });
    s.event({ type: "keydown", isTrusted: true, code: "KeyA", target: { value: "private" }, timeStamp });
    s.event({ type: "pointerdown", isTrusted: true, ...point, timeStamp });
    s.event({ type: "pointerdown", isTrusted: true, ...point, timeStamp });
    s.send("close", { mark: "one", documentId: "document-one" });
    s.event({ type: "keyup", isTrusted: true, code: "KeyA", timeStamp });
    const sampled = s.send("sample");
    scan([...s.messages, sampled], diagnostics);
    assert.deepEqual(sampled.interactions.map(event => [event.agent, event.miss, event.offsetTenthsMs]), [
      ["one", undefined, undefined], ["one", undefined, undefined],
      diagnostics ? [undefined, "undeclared", 0] : [undefined, undefined, undefined],
      diagnostics ? [undefined, "no_mark", undefined] : [undefined, undefined, undefined],
    ], `diagnostics: ${diagnostics}`);
  }
});
