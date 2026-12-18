import assert from "node:assert/strict";
import { test } from "node:test";
import { deferred } from "./fake-chrome.mjs";
import { press, release, setup } from "./harness.mjs";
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
  plan.navigation_guard = { origins: ["https://example.com"], domains: [], settle: { ms: 0, quiet_ms: 1 }, fail_closed_on_cancel: true, guard_popups: true };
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

async function typing(commands, observed, { field = { localName: "textarea" }, beforeKeyup, keydownCode, stampedClicks = false } = {}) {
  const f = await setup();
  new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent).listen();
  const epoch = (await f.fresh()).interaction_epoch;
  f.chrome.sentinels.get("2:0").focus(field);
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    const result = await send(target, method, params);
    if (method.startsWith("Input.")) {
      const event = (type, fields) => {
        const event = { type, target: field, ...(type === "click" && { detail: 0 }), ...fields };
        if (["keydown", "keypress", "keyup"].includes(type) || type === "click" && stampedClicks) f.chrome.inputFromCommand(2, params, event);
        else f.chrome.input(2, event);
      };
      if (params.type === "keyDown" || params.type === "rawKeyDown") event("keydown", { code: keydownCode ?? params.code });
      if (params.type === "char" || params.type === "keyDown" && params.text) event("keypress", { code: params.code });
      if (params.type === "keyUp") event("keyup", { code: params.code, target: beforeKeyup ?? field });
      observed?.(params.type, event);
      if (beforeKeyup && params.type === "keyDown") f.chrome.sentinels.get("2:0").focus(beforeKeyup);
    }
    return result;
  };
  return { f, epoch, run: () => f.run({ ...f.cdp(commands), interaction_epoch: epoch }) };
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
    ...["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Home", "End", "PageUp", "PageDown"].map(code => [code]),
  ]) {
    const field = inputType ? { localName: "textarea" } : { localName: "input", type: "range" };
    const { epoch, run } = await typing([key("keyDown", code), key("keyUp", code)], (type, event) => {
      if (type === "keyDown") inputType ? textEvents(event, inputType) : event("input");
    }, { field });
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

test("an arrow key can match input only on a reviewed focused native control", async () => {
  const native = [{ localName: "select" }, ...["range", "number", "date", "datetime-local", "month", "week", "time"].map(type => ({ localName: "input", type }))];
  const other = [{ localName: "textarea" }, { localName: "div", isContentEditable: true }, { localName: "input", type: "text" }];
  for (const field of [...native, ...other]) {
    const { f, epoch, run } = await typing([key("keyDown", "ArrowDown"), key("keyUp", "ArrowDown")], (type, event) => {
      if (type === "keyDown") event("input");
    }, { field });
    if (native.includes(field)) assert.equal((await run()).interaction_epoch, epoch);
    else {
      await assert.rejects(run(), { reason: "interaction_epoch_changed" });
      assert.equal(await f.epochs.sample(2), epoch + 1);
    }
  }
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
    ["keyDown", checkbox, checkbox, undefined, true], ["keyUp", checkbox, checkbox, undefined, true],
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

test("a lost close expires after one second and a new mark replaces the old one", () => {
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
  const scan = observations => {
    for (const { interactions } of observations) for (const event of interactions) {
      assert.deepEqual(Object.keys(event).sort(), (event.agent ? ["agent", "at", "kind", "sequence"] : ["at", "kind", "sequence"]));
    }
  };
  assert.throws(() => scan([{ interactions: [{ sequence: 1, at: 0, kind: "keydown", agent: "one", code: "KeyA" }] }]), assert.AssertionError);
  const s = sentinel();
  const timestamp = earlier();
  const timeStamp = s.eventTimestamp(timestamp);
  mark(s, "one", [{ kind: "keydown", code: "KeyA" }, { kind: "pointerdown", x: 10, y: 20, button: 0 }], timestamp);
  s.event({ type: "keydown", isTrusted: true, code: "KeyA", target: { value: "private" }, timeStamp });
  s.event({ type: "pointerdown", isTrusted: true, ...point, timeStamp });
  s.event({ type: "pointerdown", isTrusted: true, ...point, timeStamp });
  const sampled = s.send("sample");
  scan([...s.messages, sampled]);
  assert.deepEqual(sampled.interactions.map(event => event.agent), ["one", "one", undefined]);
});
