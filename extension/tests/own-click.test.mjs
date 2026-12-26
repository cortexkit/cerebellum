import assert from "node:assert/strict";
import { test } from "node:test";
import { createContext, runInContext } from "node:vm";
import { BrowserEvents } from "../events.mjs";
import { expectedInput } from "../input-frame.mjs";
import { NativeBridge } from "../native.mjs";
import { guardPolicy, press, route, setup, turn } from "./harness.mjs";
import { sentinel } from "./sentinel-fixture.mjs";

// What a page answers to the agent's own click or key, in the order that real
// Chrome delivers it, must not count as the person's. The person's own input
// must, also right after the agent's and at the same place.
const label = { localName: "label" };
const checkbox = { localName: "input", type: "checkbox" };
const radio = { localName: "input", type: "radio" };
const at = { clientX: 10, clientY: 20, button: 0 };

async function click({ target, control, before, after } = {}) {
  const f = await setup();
  new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent).listen();
  const epoch = (await f.fresh()).interaction_epoch;
  const send = f.chrome.debugger.sendCommand;
  const observer = f.chrome.sentinels.get("2:0");
  f.chrome.debugger.sendCommand = async (tab, method, params) => {
    const result = await send(tab, method, params);
    if (method === press.method) {
      f.chrome.mouseEvents(2, params, { target, control, before: (type, node) => before?.({ f, observer, params, type, node }) });
      if (params.type === "mouseReleased") after?.({ f, observer, params });
      observer.nextTask();
    }
    return result;
  };
  return { f, epoch, run: () => f.run(f.input(epoch)) };
}
const kept = async options => {
  const { epoch, run } = await click(options);
  assert.equal((await run()).interaction_epoch, epoch);
};
const counted = async (options, cause, times = 1) => {
  const { f, epoch, run } = await click(options);
  await assert.rejects(run(), error => {
    assert.equal(error.reason, "interaction_epoch_changed");
    assert.equal(error.detail.interaction_cause, cause);
    return true;
  });
  assert.equal(await f.epochs.sample(2), epoch + times);
};

test("the agent's click on a label, a checkbox or a radio isn't the person's", async () => {
  await kept({ target: label, control: { localName: "input", type: "text" } });
  await kept({ target: label, control: checkbox });
  await kept({ target: label, control: radio });
  await kept({ target: checkbox });
  await kept({ target: radio });
});

test("a person's click on the same label counts right after the agent's, at the same place", async () => {
  for (const wait of [0, 5]) {
    await counted({ target: label, control: checkbox, after: ({ f, observer }) => {
      observer.advance(wait);
      for (const type of ["pointerdown", "mousedown", "pointerup", "mouseup", "click"]) f.chrome.input(2, { type, ...at, target: label });
      f.chrome.input(2, { type: "click", ...at, target: checkbox });
      f.chrome.input(2, { type: "input", target: checkbox });
    } }, "input.click.main", 6);
  }
});

test("a forwarded click needs the agent's stamp, comes once, and follows the agent's click directly", async () => {
  // A second click at the same place with the current time is a person's.
  await counted({ after: ({ f }) => f.chrome.input(2, { type: "click", ...at, target: checkbox }) }, "input.click.main");
  await counted({ target: label, control: checkbox, after: ({ f, params }) => f.chrome.inputFromCommand(2, params, { type: "click", ...at }) }, "input.click.main");
  await counted({ target: label, control: checkbox, before: ({ f, type, node }) => {
    if (type === "click" && node === checkbox) f.chrome.input(2, { type: "wheel", ...at });
  } }, "input.click.main", 2);
});

test("a script may switch a checkbox at any time, but a person's click on it counts", async () => {
  const f = await setup();
  new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent).listen();
  const epoch = (await f.fresh()).interaction_epoch;
  for (const target of [checkbox, radio]) f.chrome.input(2, { type: "input", target });
  assert.equal(await f.epochs.sample(2), epoch);
  // The same event at any other control is the only sign of some changes, such
  // as a color or an option picked from Chrome's own window.
  for (const target of [{ localName: "select" }, { localName: "input", type: "color" }, { localName: "input", type: "text" }]) f.chrome.input(2, { type: "input", target });
  assert.equal(await f.epochs.sample(2), epoch + 3);
  f.chrome.input(2, { type: "click", target: checkbox });
  f.chrome.input(2, { type: "input", target: checkbox });
  assert.equal(await f.epochs.sample(2), epoch + 4);
});

test("an edit by the page's script counts only once the agent's click is over", async () => {
  const edit = (f, fields = {}) => f.chrome.input(2, { type: "input", inputType: "formatBold", target: { localName: "div" }, ...fields });
  await kept({ after: ({ f }) => { edit(f); edit(f, { inputType: "insertText" }); } });
  await kept({ before: ({ f, type }) => { if (type === "mouseup") edit(f); } });
  // After the task of the agent's click it could be anyone's.
  await counted({ after: ({ f, observer }) => { observer.nextTask(); edit(f); } }, "input.input.main");
  // Text that a person pastes or dictates announces itself first.
  await counted({ after: ({ f }) => { f.chrome.input(2, { type: "beforeinput", inputType: "insertFromPaste" }); edit(f, { inputType: "insertFromPaste" }); } }, "input.input.main", 2);
  // A choice from one of Chrome's own windows has no input type.
  await counted({ after: ({ f }) => edit(f, { inputType: undefined }) }, "input.input.main");
});

test("a page that is busy for seconds between the events of one click leaves it the agent's", async () => {
  await kept({ target: label, control: checkbox, before: ({ observer, type }) => { if (type !== "pointerdown") observer.advance(1500); } });
  // The person's own click waits as long, but has its own time.
  await counted({ before: ({ f, observer, type }) => {
    if (type !== "click") return;
    observer.advance(1500);
    f.chrome.input(2, { type: "click", ...at });
  } }, "input.click.main");
});

test("a slow computer delays the click but never sends it without its mark's expectations", async t => {
  const slow = async (milliseconds, wrap) => {
    const { f, epoch, run } = await click();
    const send = f.chrome.debugger.sendCommand;
    f.chrome.debugger.sendCommand = async (tab, method, params) => {
      if (method === "Page.getLayoutMetrics") await new Promise(resolve => setTimeout(resolve, milliseconds));
      return send(tab, method, params);
    };
    wrap?.(f);
    return { f, epoch, run };
  };
  const { epoch, run } = await slow(400);
  assert.equal((await run()).interaction_epoch, epoch);

  // Chrome never answers: the plan ends before anything is sent.
  const { f, epoch: before } = await slow(60_000);
  const state = await f.agent.prepare(route, f.input(before), 50);
  const wait = f.agent.waitForInputStamp.bind(f.agent);
  f.agent.waitForInputStamp = (state, frameId) => { state.replyDeadline = performance.now() + 1100; return wait(state, frameId); };
  try {
    await assert.rejects(f.agent.execute(state), error => error.reason === "observer_unavailable" && error.detail.observer_problem === "sample_timeout");
    assert.equal(state.input, false);
    assert.equal(f.chrome.calls.some(call => call[2] === press.method), false);
    assert.equal(await f.epochs.sample(2), before);
  } finally { await f.agent.finish(state); }
});

test("a mark acknowledged after 400 ms still opens the way for the click", async () => {
  const { f, epoch, run } = await click();
  const send = f.chrome.tabs.sendMessage;
  f.chrome.tabs.sendMessage = async (...args) => {
    const reply = await send(...args);
    if (args[1].operation === "mark") await new Promise(resolve => setTimeout(resolve, 400));
    return reply;
  };
  assert.equal((await run()).interaction_epoch, epoch);
});

test("a click that Chrome makes from the agent's key carries its stamp; any other counts", () => {
  const timestamp = (Date.now() - 30000) / 1000;
  const run = (events, { code = "Enter", text = "\r", focused = null } = {}) => {
    const s = sentinel();
    s.focus(focused);
    s.send("mark", { mark: "key", documentId: "document-one", timestamp, ...expectedInput({ method: "Input.dispatchKeyEvent", params: { type: "keyDown", code, text } }) });
    for (const [type, stamped, fields] of events) s.event({ type, isTrusted: true, code, ...(stamped && { timeStamp: s.eventTimestamp(timestamp) }), ...fields });
    return s.send("sample").interactions.map(event => event.agent === "key");
  };
  const summary = { target: { localName: "summary" }, detail: 0 };
  // Enter clicks a link before its keypress and a summary after it.
  assert.deepEqual(run([["keydown", true], ["click", true, summary]]), [true, true]);
  assert.deepEqual(run([["keydown", true], ["keypress", true], ["click", true, summary]]), [true, true, true]);
  assert.deepEqual(run([["keydown", true], ["keypress", true], ["click", false, summary]]), [true, true, false]);
  assert.deepEqual(run([["click", true, summary]]), [false]);
  assert.deepEqual(run([["keydown", true], ["wheel", false], ["click", true, summary]]), [true, false, false]);
  assert.deepEqual(run([["keydown", true], ["click", true, { ...summary, detail: 1 }]]), [true, false]);

  // An arrow key clicks the next radio button of a group.
  const next = { target: radio, detail: 0 };
  assert.deepEqual(run([["keydown", true], ["click", true, next]], { code: "ArrowDown", text: undefined }), [true, true]);
  assert.deepEqual(run([["keydown", true], ["click", false, next]], { code: "ArrowDown", text: undefined }), [true, false]);

  // Enter on a checkbox submits its form. That click has the current time, so
  // only one on the form's own submit button is the agent's.
  const submit = { localName: "button", type: "submit", matches: () => false };
  const form = { getRootNode: () => ({ querySelectorAll: () => [submit] }) };
  submit.form = form;
  const focused = { ...checkbox, form };
  for (const [target, own] of [[submit, true], [{ ...submit }, false]]) {
    assert.deepEqual(run([["keydown", true], ["keypress", true], ["click", false, { target, detail: 0 }]], { focused }), [true, true, own]);
  }
});

// The real functions of the focus checks run on this page, in the one isolated
// world that they share.
async function keyPage(t) {
  const f = await setup();
  new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent).listen();
  t.after(() => f.agent.popupNavigationRules.active?.close());
  f.chrome.tabData.get(2).url = "https://example.com/";
  const list = f.chrome.webNavigation.getAllFrames;
  f.chrome.webNavigation.getAllFrames = async args => (await list(args)).map(frame => ({ ...frame, parentFrameId: -1 }));
  const epoch = (await f.fresh()).interaction_epoch;
  const document = { hasFocus: () => true };
  const element = localName => ({ localName, ownerDocument: document, getRootNode: () => document });
  const page = { document, field: element("div"), other: element("div"), onKey: () => {}, beforeKey: () => {} };
  document.activeElement = page.field;
  const listeners = new Set();
  const world = createContext({
    addEventListener: (type, listener) => { assert.equal(type, "keydown"); listeners.add(listener); },
    removeEventListener: (_type, listener) => listeners.delete(listener),
  });
  page.keydown = (target, isTrusted = true) => { for (const listener of [...listeners]) listener({ isTrusted, composedPath: () => [target] }); };
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (tab, method, params) => {
    if (method === "DOM.resolveNode") return { object: { objectId: "field" } };
    if (method === "Runtime.callFunctionOn") return { result: { value: runInContext(`(${params.functionDeclaration})`, world).call(page.field) } };
    if (method === "Input.dispatchKeyEvent") {
      if (params.type === "keyDown") page.beforeKey();
      const target = document.activeElement;
      f.chrome.inputFromCommand(2, params, { type: params.type === "keyUp" ? "keyup" : "keydown", code: params.code, target });
      if (params.type === "keyDown") { page.keydown(target); page.onKey(); }
    }
    return send(tab, method, params);
  };
  const enter = { key: "Enter", code: "Enter", windowsVirtualKeyCode: 13 };
  const scope = { frame_id: "root", loader_id: "loader", session_id: "root" };
  const commands = [{ type: "keyDown", ...enter, focusBackendNodeId: 31 }, { type: "keyUp", ...enter }].map(params => ({ method: "Input.dispatchKeyEvent", ...scope, params }));
  return { page, run: () => f.run({ ...f.cdp(commands), interaction_epoch: epoch, navigation_guard: guardPolicy() }), epoch };
}

test("a key that opens a list and moves the focus there is confirmed by where it arrived", async t => {
  const { page, run, epoch } = await keyPage(t);
  page.onKey = () => { page.document.activeElement = page.other; };
  assert.equal((await run()).interaction_epoch, epoch);
});

test("a key that arrives elsewhere stays unconfirmed, whatever the page dispatches itself", async t => {
  const { page, run } = await keyPage(t);
  page.beforeKey = () => {
    page.keydown(page.field, false);
    page.document.activeElement = page.other;
  };
  await assert.rejects(run(), error => error.reason === "type_focus_not_ready" && error.detail.input_dispatched === true);
});

test("the refusal names what counted, but not to a service that doesn't know the field", async () => {
  for (const [revision, cause] of [[43, "input.wheel.main"], [42, undefined]]) {
    const f = await setup();
    new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent).listen();
    const bridge = new NativeBridge(f.chrome, f.agent);
    bridge.connect();
    const port = f.chrome.ports.at(-1);
    port.onMessage.emit({ type: "host_accepted", protocol: 1, epoch: 50 });
    const send = (id, body) => port.onMessage.emit({ type: "relay", message: { id, epoch: 50, body } });
    send(0, { type: "contract", revision });
    const claim = await f.agent.prepare(route, { version: 2, action: "claim_tab", tab: f.record.handle }, 50);
    await f.agent.execute(claim);
    await f.agent.finish(claim);
    const epoch = (await f.fresh()).interaction_epoch;
    f.chrome.input(2, { type: "wheel", ...at });
    send(1, { type: "attach", route, command: f.input(epoch) });
    const last = type => port.sent.find(frame => frame.message.body.type === type)?.message.body;
    while (!last("attached")) await turn();
    send(1, { type: "dispatch" });
    while (!last("refused")) await turn();
    assert.deepEqual(JSON.parse(last("refused").reason), { reason: "interaction_epoch_changed", ...(cause && { interaction_cause: cause }), extension_revision: revision });
  }
});
