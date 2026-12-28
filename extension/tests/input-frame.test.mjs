import assert from "node:assert/strict";
import { test } from "node:test";
import { runInNewContext } from "node:vm";
import { classifyCommand } from "../commands.mjs";
import { BrowserEvents } from "../events.mjs";
import typeClearState from "../type-clear.mjs";
import { deferred } from "./fake-chrome.mjs";
import { guardPolicy, press, release, setup, turn } from "./harness.mjs";

const focus = { method: "Emulation.setFocusEmulationEnabled", params: { enabled: true } };
const key = type => ({ method: "Input.dispatchKeyEvent", params: { type, key: "Escape" } });
const input = f => f.chrome.calls.filter(call => call[0] === "cdp" && call[2].startsWith("Input."));

const hasFocus = { method: "Extension.hasFocus", frame_id: "root", loader_id: "loader", session_id: "root", params: { backendNodeId: 31 } };

test("the focus check only accepts a backend node id in a committed frame scope", () => {
  assert.equal(classifyCommand(hasFocus), "read");
  for (const command of [
    { ...hasFocus, loader_id: "" },
    { ...hasFocus, frame_id: undefined },
    { ...hasFocus, params: { backendNodeId: 0 } },
    { ...hasFocus, params: { backendNodeId: 31, executionContextId: 9 } },
    { ...hasFocus, params: { backendNodeId: 31, objectId: "node" } },
  ]) assert.throws(() => classifyCommand(command), { reason: "invalid_command" });
});

async function focusFixture() {
  const f = await setup();
  const url = "https://example.com/";
  f.chrome.tabData.get(2).url = url;
  f.chrome.webNavigation.getAllFrames = async () => [{ frameId: 0, parentFrameId: -1, url }];
  const epoch = (await f.fresh()).interaction_epoch;
  const run = (command = hasFocus) => f.run({ ...f.cdp([command]), interaction_epoch: epoch });
  return { f, run, epoch };
}

test("the keyboard focus check trusts the isolated result when the page result disagrees", async () => {
  const { f, run } = await focusFixture();
  const root = { activeElement: {} };
  const field = { ownerDocument: { hasFocus: () => true }, getRootNode: () => root };
  const send = f.chrome.debugger.sendCommand;
  let worldCreated = false;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    if (method === "Page.createIsolatedWorld") {
      assert.deepEqual(target, { tabId: 2 });
      assert.equal(params.frameId, "root");
      worldCreated = true;
      return { executionContextId: 42 };
    }
    if (method === "DOM.resolveNode") {
      assert.equal(params.backendNodeId, 31);
      return { object: { objectId: worldCreated && params.executionContextId === 42 ? "isolated-field" : "page-field" } };
    }
    if (method === "Runtime.callFunctionOn") {
      const readFocus = runInNewContext(`(${params.functionDeclaration})`);
      return { result: { value: params.objectId === "isolated-field" ? readFocus.call(field) : true } };
    }
    return send(target, method, params);
  };
  assert.deepEqual((await run()).results, [{ result: { result: { value: false } } }]);
  root.activeElement = field;
  assert.deepEqual((await run()).results, [{ result: { result: { value: true } } }]);
  assert.equal(input(f).length, 0);
});

test("focus from a changed frame or interaction epoch cannot authorize input", async () => {
  for (const change of ["frame", "interaction"]) {
    const { f, run } = await focusFixture();
    const send = f.chrome.debugger.sendCommand;
    let sampled = false;
    f.chrome.debugger.sendCommand = async (target, method, params) => {
      if (method === "DOM.resolveNode") return { object: { objectId: "isolated-field" } };
      if (method === "Runtime.callFunctionOn") {
        sampled = true;
        if (change === "interaction") f.chrome.input(2, { type: "keydown" });
        return { result: { value: true } };
      }
      const reply = await send(target, method, params);
      if (sampled && change === "frame" && method === "Page.getFrameTree") reply.frameTree.frame.loaderId = "replacement";
      return reply;
    };
    await assert.rejects(run(), { reason: change === "frame" ? "frame_stale" : "interaction_epoch_changed" });
    assert.equal(sampled, true);
    assert.equal(input(f).length, 0);
  }
});

async function guardedKeyboard(t) {
  const { f, run, epoch } = await focusFixture();
  t.after(() => f.agent.popupNavigationRules.active?.close());
  const scope = { frame_id: "root", loader_id: "loader", session_id: "root" };
  const send = f.chrome.debugger.sendCommand;
  const seen = [];
  let active = true;
  let blurOnInput = false;
  f.chrome.debugger.sendCommand = (target, method, params) => {
    seen.push(method);
    if (method === "DOM.resolveNode") {
      assert.equal(params.backendNodeId, 31);
      return Promise.resolve({ object: { objectId: "isolated-field" } });
    }
    if (method === "Runtime.callFunctionOn") return Promise.resolve({ result: { value: active } });
    if (blurOnInput && method.startsWith("Input.")) active = false;
    return send(target, method, params);
  };
  const insert = { method: "Input.insertText", params: { text: "42", focusBackendNodeId: 31 } };
  const end = ["keyDown", "keyUp"].map(type => ({ method: "Input.dispatchKeyEvent", params: {
    type, key: "End", code: "End", windowsVirtualKeyCode: 35, ...(type === "keyDown" ? { focusBackendNodeId: 31 } : {}),
  } }));
  const act = commands => f.run({
    ...f.cdp([focus, ...commands].map(command => ({ ...command, ...scope }))), interaction_epoch: epoch,
    navigation_guard: guardPolicy(),
  });
  return { f, run, act, insert, end, seen, blurred: () => { active = false; }, blurOnInput: () => { blurOnInput = true; } };
}

test("guarded insertion refuses if focus moves after an earlier passing probe", async t => {
  const { f, run, act, insert, blurred } = await guardedKeyboard(t);
  assert.equal((await run()).results[0].result.result.value, true);
  // The live tabs.query membership check runs after the earlier focus probe and before dispatch.
  const query = f.chrome.tabs.query;
  f.chrome.tabs.query = options => { blurred(); return query(options); };
  await assert.rejects(act([insert]), { reason: "type_focus_not_ready" });
  assert.equal(input(f).length, 0);
});

test("the first character after a clear is refused if the editor refilled", async t => {
  const { f, act } = await guardedKeyboard(t);
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = (target, method, params) => {
    if (method === "Runtime.callFunctionOn" && params.functionDeclaration === typeClearState.toString()) {
      assert.equal(params.objectId, "isolated-field");
      return Promise.resolve({ result: { value: { kind: ".cm-editor", empty: false, modifiers: 2 } } });
    }
    return send(target, method, params);
  };
  const char = { method: "Input.dispatchKeyEvent", params: { type: "char", text: "x", focusBackendNodeId: 31, clearKind: ".cm-editor" } };
  await assert.rejects(act([char]), { reason: "type_clear_not_ready" });
  assert.equal(input(f).length, 0);
});

test("the clear uses a scoped native selection or sends the editor its platform shortcut", async t => {
  for (const [kind, modifiers] of [["field", 0], [".cm-editor", 2], [".cm-editor", 4]]) {
    const { f, act } = await guardedKeyboard(t);
    const send = f.chrome.debugger.sendCommand;
    const prepare = { method: "Extension.prepareTypeClear", params: { backendNodeId: 31 } };
    const keys = ["keyDown", "keyUp"].map(type => ({ method: "Input.dispatchKeyEvent", params: {
      type, key: "a", code: "KeyA", windowsVirtualKeyCode: 65,
      modifiers: { $result: 1, path: ["result", "value", "modifiers"] },
      ...(type === "keyDown" ? { focusBackendNodeId: 31 } : {}),
    } }));
    f.chrome.debugger.sendCommand = (target, method, params) => {
      if (method === "Runtime.callFunctionOn" && params.functionDeclaration === typeClearState.toString()) {
        assert.deepEqual(params.arguments, [{ value: "prepare" }]);
        return Promise.resolve({ result: { value: { kind, empty: false, modifiers } } });
      }
      return send(target, method, params);
    };
    await act([prepare, ...keys]);
    assert.deepEqual(input(f).map(call => [call[3].type, call[3].modifiers]), modifiers ? [["keyDown", modifiers], ["keyUp", modifiers]] : []);
  }
});

function renderClearState() {
  class HTMLInputElement {}
  class HTMLTextAreaElement {}
  const sample = runInNewContext(`(${typeClearState})`, {
    HTMLInputElement, HTMLTextAreaElement, navigator: { platform: "Linux" },
    getComputedStyle: () => ({ visibility: "visible", opacity: "1" }),
  });
  const focus = field => Object.assign(field, {
    isConnected: true, ownerDocument: { hasFocus: () => true },
    getRootNode: () => ({ activeElement: field }), matches: () => false,
    getBoundingClientRect: () => ({ width: 100, height: 20 }),
  });
  return { sample, focus, HTMLInputElement };
}

test("the first character replaces a refilled visible native field", async t => {
  for (const [initial, text] of [["0", "25"], ["__/__/____", "11/03/2026"]]) {
    const { f, act } = await guardedKeyboard(t);
    const { sample, focus, HTMLInputElement } = renderClearState();
    let selected = false;
    const field = focus(Object.assign(new HTMLInputElement(), { value: initial, validity: { badInput: false }, select: () => { selected = true; } }));
    const send = f.chrome.debugger.sendCommand;
    f.chrome.debugger.sendCommand = (target, method, params) => {
      if (method === "Runtime.callFunctionOn" && params.functionDeclaration === typeClearState.toString()) {
        return Promise.resolve({ result: { value: sample.call(field, ...params.arguments.map(arg => arg.value)) } });
      }
      if (method === "Input.dispatchKeyEvent" && params.type === "char") {
        field.value = (selected ? "" : field.value) + params.text;
        selected = false;
      }
      return send(target, method, params);
    };
    await act([...text].map((char, index) => ({ method: "Input.dispatchKeyEvent", params: {
      type: "char", text: char, focusBackendNodeId: 31, ...(index === 0 ? { clearKind: "field" } : {}),
    } })));
    assert.equal(field.value, text);
  }
});

test("a tiny input outside an editor sends no clear keys", async t => {
  const { f, act } = await guardedKeyboard(t);
  const { sample, focus, HTMLInputElement } = renderClearState();
  const field = focus(Object.assign(new HTMLInputElement(), { value: "search", validity: { badInput: false } }));
  field.getBoundingClientRect = () => ({ width: 2, height: 20 });
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = (target, method, params) => {
    if (method === "Runtime.callFunctionOn" && params.functionDeclaration === typeClearState.toString()) {
      return Promise.resolve({ result: { value: sample.call(field, ...params.arguments.map(arg => arg.value)) } });
    }
    return send(target, method, params);
  };
  const error = await act([
    { method: "Extension.prepareTypeClear", params: { backendNodeId: 31 } },
    ...["keyDown", "keyUp"].map(type => ({ method: "Input.dispatchKeyEvent", params: {
      type, key: "Backspace", code: "Backspace", windowsVirtualKeyCode: 8,
      ...(type === "keyDown" ? { focusBackendNodeId: 31 } : {}),
    } })),
  ]).then(() => null, error => error);
  assert.equal(input(f).length, 0, "an unidentifiable mirror must not receive Backspace");
  assert.equal(error?.reason, "type_clear_not_ready");
  assert.equal(error?.detail.input_dispatched, false);
});

test("rich-text emptiness ignores only Slate placeholders and zero-width markers", () => {
  const { sample, focus } = renderClearState();
  const placeholder = { textContent: "Message #general", innerText: "Message #general", parentElement: { closest: () => null }, closest: () => placeholder };
  const root = ({ text = "", rendered = text, placeholders = [], hasMention = false, breaks = 1 } = {}) => focus({
    isContentEditable: true, textContent: text, innerText: rendered,
    querySelector: () => hasMention ? { closest: () => null } : null,
    querySelectorAll: selector => selector === "[data-slate-placeholder]" ? placeholders
      : selector === "br" ? Array.from({ length: breaks }, () => ({ closest: () => null }))
        : [...placeholders, ...(hasMention ? [{ closest: () => null }] : [])],
  });
  assert.equal(sample.call(root({ text: "\uFEFFMessage #general\u200B\u2060", rendered: "Message #general\uFEFF\n", placeholders: [placeholder] })).empty, true, "empty Slate box");
  assert.equal(sample.call(root({ text: "\uFEFFMessage #general\u200B", placeholders: [placeholder], hasMention: true })).empty, false, "Slate mention without visible text");
  assert.equal(sample.call(root({ text: "\u200B", rendered: "\u200B\n" })).empty, true, "empty Draft.js block with a BR");
  assert.equal(sample.call(root({ rendered: "\n" })).empty, true, "empty Quill paragraph with a BR");
});

test("a blank editor mirror is not sufficient evidence about its document", () => {
  class HTMLInputElement {}
  class HTMLTextAreaElement {}
  const visible = { getBoundingClientRect: () => ({ width: 100, height: 20 }) };
  let gap = false;
  const area = { ...visible, textContent: "offscreen text", innerText: "offscreen text",
    querySelector: selector => selector.includes(".cm-gap") && gap,
    querySelectorAll: selector => selector === ".cm-line" ? [visible] : [] };
  const editor = { matches: name => name === ".cm-editor", querySelector: name => name === ".cm-content" && area };
  const mirror = Object.assign(new HTMLTextAreaElement(), { ...visible, isConnected: true, value: "", validity: { badInput: false },
    ownerDocument: { hasFocus: () => true }, getRootNode: () => ({ activeElement: mirror }), matches: () => false, parentElement: editor });
  const sample = runInNewContext(`(${typeClearState})`, {
    HTMLInputElement, HTMLTextAreaElement, navigator: { platform: "MacIntel" },
    getComputedStyle: () => ({ visibility: "visible", opacity: "1" }),
  });
  assert.equal(sample.call(mirror).empty, false);
  area.textContent = area.innerText = "";
  gap = true;
  assert.equal(sample.call(mirror).empty, false);
  gap = false;
  assert.equal(sample.call(mirror).empty, true);
  assert.equal(sample.call(mirror).modifiers, 4);
  mirror.parentElement = undefined;
  assert.equal(sample.call(mirror).kind, "field");
  assert.equal(sample.call(mirror).empty, true);
  mirror.getBoundingClientRect = () => ({ width: 1, height: 1 });
  assert.equal(sample.call(mirror).kind, "mirror");
  assert.equal(sample.call(mirror).empty, false);
});

test("the End caret path sends neither key event if the field is not focused", async t => {
  const { f, act, end, blurred } = await guardedKeyboard(t);
  blurred();
  await assert.rejects(act(end), { reason: "type_focus_not_ready" });
  assert.equal(input(f).length, 0);
});

test("guarded insertion reports focus loss after input, without leaking the focus parameter to CDP", async t => {
  const { f, act, insert, seen, blurOnInput } = await guardedKeyboard(t);
  blurOnInput();
  await assert.rejects(act([insert]), error => error.reason === "type_focus_not_ready" && error.detail.input_dispatched === true);
  assert.deepEqual(input(f).map(call => call[3]), [{ text: "42" }]);
  const sent = seen.indexOf("Input.insertText");
  assert.equal(seen[sent - 1], "Runtime.callFunctionOn", "focus is the final CDP read before input");
  assert.ok(seen.slice(sent + 1).includes("Runtime.callFunctionOn"), "the same attachment reads focus again after sending input");
});

test("guarded key readback happens after the matching release and leaves no cleanup obligation", async t => {
  const { f, act, end, seen, blurOnInput } = await guardedKeyboard(t);
  blurOnInput();
  await assert.rejects(act(end), error => error.reason === "type_focus_not_ready" && error.detail.input_dispatched === true);
  const events = input(f).map(([, , , { timestamp: _timestamp, ...params }]) => params);
  assert.deepEqual(events, ["keyDown", "keyUp"].map(type => ({ type, key: "End", code: "End", windowsVirtualKeyCode: 35 })));
  assert.equal(seen[seen.indexOf("Input.dispatchKeyEvent") - 1], "Runtime.callFunctionOn");
  assert.ok(seen.slice(seen.lastIndexOf("Input.dispatchKeyEvent") + 1).includes("Runtime.callFunctionOn"));
});

const lineBreakPair = [
  { method: "Input.dispatchKeyEvent", params: { type: "rawKeyDown", key: "Unidentified", commands: ["insertLineBreak"], focusBackendNodeId: 31 } },
  { method: "Input.dispatchKeyEvent", params: { type: "keyUp", key: "Unidentified" } },
];

async function lineBreakTarget(t, kind) {
  const { f, act, seen } = await guardedKeyboard(t);
  class HTMLInputElement {}
  class HTMLTextAreaElement {}
  const field = kind === "input" ? new HTMLInputElement() : kind === "textarea" ? new HTMLTextAreaElement() : { isContentEditable: true };
  const root = { activeElement: field };
  Object.assign(field, { ownerDocument: { hasFocus: () => true }, getRootNode: () => root });
  Object.defineProperty(field, "value", { get() { throw new Error("Focus sampling must not read the field value"); } });
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = (target, method, params) => {
    if (method !== "Runtime.callFunctionOn") return send(target, method, params);
    seen.push(method);
    assert.equal(params.objectId, "isolated-field");
    const sample = runInNewContext(`(${params.functionDeclaration})`, { HTMLInputElement, HTMLTextAreaElement });
    return Promise.resolve({ result: { value: sample.call(field) } });
  };
  return { f, act, root, seen };
}

test("a guarded line break on a focused single-line input sends neither key event", async t => {
  const { f, act, seen } = await lineBreakTarget(t, "input");
  const result = await act(lineBreakPair);
  assert.equal(input(f).length, 0);
  assert.equal(seen.filter(method => method === "Runtime.callFunctionOn").length, 1, "one bound focus sample decides whether to type");
  assert.deepEqual(result.results.slice(1), [{ result: {} }, { result: {} }]);
});

test("guarded line breaks keep both key events on textarea and contenteditable targets", async t => {
  for (const kind of ["textarea", "contenteditable"]) {
    const { f, act, seen } = await lineBreakTarget(t, kind);
    await act(lineBreakPair);
    assert.deepEqual(input(f).map(call => call[3].type), ["rawKeyDown", "keyUp"], kind);
    assert.deepEqual(input(f)[0][3].commands, ["insertLineBreak"], kind);
    assert.equal(seen[seen.indexOf("Input.dispatchKeyEvent") - 1], "Runtime.callFunctionOn", kind);
    assert.equal(seen.filter(method => method === "Runtime.callFunctionOn").length, 2, kind);
  }
});

test("a line-break target without verified focus refuses before either key event", async t => {
  const { f, act, root } = await lineBreakTarget(t, "input");
  root.activeElement = {};
  await assert.rejects(act(lineBreakPair), { reason: "type_focus_not_ready" });
  assert.equal(input(f).length, 0);
});

function tabPair(shift = false) {
  return ["keyDown", "keyUp"].map(type => ({ method: "Input.dispatchKeyEvent", params: {
    type, key: "Tab", code: "Tab", windowsVirtualKeyCode: 9, ...(shift ? { modifiers: 8 } : {}),
    ...(type === "keyDown" ? { focusBackendNodeId: 31 } : {}),
  } }));
}

async function tabReadback(t, afterRelease) {
  const { f, act, insert, end, seen } = await guardedKeyboard(t);
  const samples = [];
  const document = { hasFocus: () => true };
  class ShadowRoot {
    constructor(host, activeElement) { Object.assign(this, { host, activeElement }); }
  }
  class Element {
    constructor(localName) {
      this.localName = localName;
      this.namespaceURI = "http://www.w3.org/1999/xhtml";
      this.ownerDocument = document;
      this.isConnected = true;
      this.shadowRoot = null;
    }
    getRootNode() { return this.root ?? this.ownerDocument; }
    matches(selector) {
      assert.equal(selector, ":focus");
      return this === this.getRootNode().activeElement;
    }
    get value() { throw new Error("Focus readback must not read field contents"); }
  }
  const field = new Element("input");
  const next = new Element("button");
  document.activeElement = field;
  document.body = new Element("body");
  document.documentElement = new Element("html");
  const observe = { document, field, next, Element, ShadowRoot };
  const send = f.chrome.debugger.sendCommand;
  let released = false;
  let loaderChanged = false;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    if (method === "Runtime.callFunctionOn") {
      assert.deepEqual(target, { tabId: 2 });
      assert.equal(params.objectId, "isolated-field");
      assert.equal(params.returnByValue, true);
      assert.equal(params.arguments, undefined);
      seen.push(method);
      samples.push(released ? "after release" : "before input");
      if (released && observe.reply) return observe.reply;
      try {
        const read = runInNewContext(`(${params.functionDeclaration})`, { document, Element, ShadowRoot, addEventListener: () => {} });
        return { result: { value: read.call(field) } };
      } catch {
        return { exceptionDetails: { text: "Uncaught" } };
      }
    }
    const reply = await send(target, method, params);
    if (method === "Page.getFrameTree" && loaderChanged) reply.frameTree.frame.loaderId = "replacement";
    if (method === "Input.insertText" || method === "Input.dispatchKeyEvent" && params.type === "keyUp") {
      released = true;
      afterRelease?.(observe, () => { loaderChanged = true; });
    }
    return reply;
  };
  return { f, act, insert, end, seen, samples, ...observe };
}

for (const shift of [false, true]) {
  const name = shift ? "Shift+Tab" : "Tab";
  test(`guarded ${name} confirms a new local focus after the pair`, async t => {
    const { f, act, seen, samples } = await tabReadback(t, ({ document, next }) => { document.activeElement = next; });
    await act(tabPair(shift));
    assert.deepEqual(input(f).map(([, , , { timestamp: _timestamp, ...params }]) => params), tabPair(shift).map(({ params: { focusBackendNodeId, ...params } }) => params));
    assert.deepEqual(samples, ["before input", "after release"]);
    assert.equal(seen[seen.indexOf("Input.dispatchKeyEvent") - 1], "Runtime.callFunctionOn");
  });

  test(`guarded ${name} accepts the same focused element if the page consumes the key`, async t => {
    const { f, act, samples } = await tabReadback(t);
    await act(tabPair(shift));
    assert.deepEqual(samples, ["before input", "after release"]);
    assert.equal(input(f).length, 2);
  });

  test(`guarded ${name} sends neither event if the initial focus check fails`, async t => {
    const { f, act, document, next, samples } = await tabReadback(t);
    document.activeElement = next;
    await assert.rejects(act(tabPair(shift)), error => error.reason === "type_focus_not_ready" && error.detail?.input_dispatched !== true);
    assert.deepEqual(samples, ["before input"]);
    assert.equal(input(f).length, 0);
  });
}

function shadowFocus({ document, Element, ShadowRoot }, active, open) {
  const host = new Element("focus-host");
  active.root = new ShadowRoot(host, active);
  if (open) host.shadowRoot = active.root;
  document.activeElement = host;
}

test("guarded Tab confirms local focus inside an exposed shadow root", async t => {
  const { f, act } = await tabReadback(t, observation => shadowFocus(observation, observation.next, true));
  await act(tabPair());
  assert.equal(input(f).length, 2);
});

test("guarded Tab confirms unchanged focus inside the original node's closed shadow root", async t => {
  const observation = await tabReadback(t);
  shadowFocus(observation, observation.field, false);
  await observation.act(tabPair());
  assert.equal(input(observation.f).length, 2);
});

test("guarded Tab preserves unchanged focus on an original div", async t => {
  const { f, act, field } = await tabReadback(t);
  field.localName = "div";
  await act(tabPair());
  assert.equal(input(f).length, 2);
});

const sentButUnconfirmed = error => error.reason === "type_focus_not_ready" && error.detail?.input_dispatched === true;

for (const [name, change] of [
  ["lost tab focus", ({ document }) => { document.hasFocus = () => false; }],
  ["a frame owner", ({ document, next }) => { next.localName = "iframe"; document.activeElement = next; }],
  ["a frame owner inside an exposed shadow root", observation => {
    observation.next.localName = "iframe";
    shadowFocus(observation, observation.next, true);
  }],
  ["a frame owner inside the original element's exposed shadow root", ({ field, next, ShadowRoot }) => {
    field.localName = "div";
    next.localName = "iframe";
    next.root = field.shadowRoot = new ShadowRoot(field, next);
  }],
  ["an opaque focus host", observation => shadowFocus(observation, observation.next, false)],
  ["an object owned by another document", ({ document, next }) => { next.ownerDocument = {}; document.activeElement = next; }],
  ["the body fallback", ({ document }) => { document.activeElement = document.body; }],
  ["the document element fallback", ({ document }) => { document.activeElement = document.documentElement; }],
  ["a detached element", ({ document, next }) => { next.isConnected = false; document.activeElement = next; }],
  ["a detached original node", ({ document, field, next }) => { field.isConnected = false; document.activeElement = next; }],
  ["an absent active element", ({ document }) => { document.activeElement = null; }],
  ["a non-element active object", ({ document }) => { document.activeElement = { ownerDocument: document, isConnected: true }; }],
  ["an unreadable reply", observation => { observation.reply = { result: { value: "true" } }; }],
  ["a renderer exception", observation => { observation.reply = { result: { value: true }, exceptionDetails: { text: "Uncaught" } }; }],
  ["a replaced loader", ({ document, next }, replaceLoader) => { document.activeElement = next; replaceLoader(); }],
]) {
  test(`guarded Tab stays unconfirmed with ${name}`, async t => {
    const { f, act } = await tabReadback(t, change);
    await assert.rejects(act(tabPair()), sentButUnconfirmed);
    assert.deepEqual(input(f).map(call => call[3].type), ["keyDown", "keyUp"]);
  });
}

test("focus movement does not confirm other keys, insertion or a noncanonical Tab pair", async t => {
  const actWithMove = async select => {
    const { f, act, insert, end } = await tabReadback(t, ({ document, next }) => { document.activeElement = next; });
    const commands = select({ insert, end });
    await assert.rejects(act(commands), sentButUnconfirmed);
    assert.equal(input(f).length, commands.length);
  };
  await actWithMove(({ insert }) => [insert]);
  await actWithMove(({ end }) => end);
  await actWithMove(() => tabPair().map(command => ({ ...command, params: { ...command.params, modifiers: 2 } })));
  await actWithMove(() => {
    const pair = tabPair();
    pair[1].params.modifiers = 8;
    return pair;
  });
});

test("a guarded keyboard plan cannot omit the focus target or send a standalone key-up", async t => {
  const { f, act, end } = await guardedKeyboard(t);
  const start = f.chrome.calls.length;
  await assert.rejects(act([{ method: "Input.insertText", params: { text: "42" } }]), { reason: "invalid_command" });
  await assert.rejects(act([end[1]]), { reason: "invalid_command" });
  assert.equal(f.chrome.calls.slice(start).some(call => call[0] === "attach"), false);
  assert.equal(input(f).length, 0);
});

test("focus-only preparation awaits a frame and does not claim input", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const frame = deferred();
  const send = f.chrome.debugger.sendCommand;
  const wait = [];
  f.chrome.debugger.sendCommand = (target, method, params) => {
    if (method === "Page.createIsolatedWorld") return Promise.resolve({ executionContextId: 55 });
    if (method !== "Runtime.evaluate") return send(target, method, params);
    if (!params.awaitPromise) return Promise.resolve({ result: { value: true } });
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

test("a page not drawn yet gets a picture of one pixel before focus emulation, a drawn one none", async () => {
  for (const drawn of [false, true]) {
    for (const shot of [() => ({ data: "" }), () => { throw new Error("no picture"); }]) {
      const f = await setup();
      const epoch = (await f.fresh()).interaction_epoch;
      const send = f.chrome.debugger.sendCommand;
      const order = [];
      f.chrome.debugger.sendCommand = async (target, method, params) => {
        if (method === "Page.createIsolatedWorld") return { executionContextId: 55 };
        if (method === "Runtime.evaluate") return { result: { value: drawn || params.awaitPromise } };
        if (method === "Page.captureScreenshot") {
          assert.deepEqual(Object.keys(target), ["tabId"], "only a tab gives pictures, not a frame's session");
          assert.deepEqual([params.clip.width, params.clip.height], [1, 1]);
          order.push("picture");
          return shot();
        }
        if (method === focus.method) order.push("focus");
        return send(target, method, params);
      };
      await f.run({ ...f.cdp([focus]), interaction_epoch: epoch });
      assert.deepEqual(order, drawn ? ["focus"] : ["picture", "focus"]);
    }
  }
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

async function checkedPress({ exact = () => true, listener = false, row = false, arm, receipt } = {}) {
  const f = await setup();
  if (arm !== undefined) f.agent.contract.named(45);
  f.chrome.tabData.get(2).url = "https://example.com/";
  const navigation = f.chrome.webNavigation.getAllFrames;
  f.chrome.webNavigation.getAllFrames = async filter => (await navigation(filter)).map(frame => ({ ...frame, parentFrameId: -1 }));
  const epoch = (await f.fresh()).interaction_epoch;
  const scope = { frame_id: "root", loader_id: "loader", session_id: "root" };
  const point = { x: 10.25, y: 20.125 };
  const clickTarget = { backendNodeId: 7, rowAncestors: row ? [8, 9] : [] };
  if (arm !== undefined) clickTarget.approvedBackendNodeId = 9;
  const commands = [
    { ...scope, ...press, params: { ...press.params, ...point, clickTarget } },
    { ...scope, ...release, params: { ...release.params, ...point } },
  ];
  const seen = [];
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = (target, method, params) => {
    seen.push({ method, params });
    if (method === "Page.getLayoutMetrics") return Promise.resolve({ cssVisualViewport: { offsetX: 0, offsetY: 0, clientWidth: 100, clientHeight: 100 } });
    if (method === "DOM.resolveNode") return Promise.resolve({ object: { objectId: `node-${params.backendNodeId}` } });
    if (method === "DOM.describeNode") return Promise.resolve({ node: { backendNodeId: 7, localName: "span" } });
    if (method === "DOMDebugger.getEventListeners") return Promise.resolve({ listeners: listener && params.objectId === "node-8" ? [{ type: "click" }] : [] });
    if (method === "Runtime.callFunctionOn") {
      const mode = params.arguments?.[0]?.value;
      return Promise.resolve({ result: { value: mode === "arm" ? arm : mode === "read" ? receipt : exact() } });
    }
    return send(target, method, params);
  };
  return { f, seen, run: extra => f.run({ ...f.cdp(commands), interaction_epoch: epoch, ...extra }) };
}

test("the guarded press uses an isolated alternate and reports a stopped pair as not dispatched", async () => {
  const { f, seen, run } = await checkedPress({ arm: true, receipt: "stopped" });
  await assert.rejects(run(), error => error.reason === "target_moved" && error.detail.input_dispatched === false);
  const methods = ["Runtime.callFunctionOn", "Input.dispatchMouseEvent"];
  assert.deepEqual(seen.filter(({ method }) => methods.includes(method)).map(({ params }) => params.type ?? params.arguments[0].value),
    [10.25, "arm", "mousePressed", "mouseReleased", "read"]);
  const armed = seen.find(({ params }) => params.arguments?.[0]?.value === "arm").params;
  assert.equal(armed.objectId, "node-9");
  assert.deepEqual(armed.arguments.slice(1), [{ value: 10.25 }, { value: 20.125 }, { objectId: "node-7" }, { objectId: "node-7" }]);
  assert.equal(input(f).length, 2);
});

test("a missing press guard target never sends input", async () => {
  const { f, run } = await checkedPress({ arm: false });
  await assert.rejects(run(), { reason: "element_intercepted" });
  assert.equal(input(f).length, 0);
});

test("a guarded press unseen in its frame reports an unconfirmed release", async () => {
  const { f, run } = await checkedPress({ arm: true, receipt: "unseen" });
  const reply = await run();
  assert.equal(reply.results.at(-1).result.press_guard, "unseen");
  assert.equal(input(f).length, 2);
});

test("a replacement hit at the press point refuses with no mouse event or owed release", async () => {
  const { f, run } = await checkedPress({ exact: () => false });
  await assert.rejects(run(), error => error.reason === "element_intercepted" && error.detail.input_dispatched !== true);
  assert.equal(input(f).length, 0);
});

test("a guarded press refuses if the hit changes during the live group query", async t => {
  let replacement = false;
  const { f, run } = await checkedPress({ exact: () => !replacement });
  t.after(() => f.agent.popupNavigationRules.active?.close());
  const query = f.chrome.tabs.query;
  f.chrome.tabs.query = async options => {
    if (options.groupId === f.tabs.groups.latest().id) {
      await turn();
      replacement = true;
    }
    return query(options);
  };
  await assert.rejects(run({ navigation_guard: guardPolicy() }), error => error.reason === "element_intercepted" && error.detail.input_dispatched !== true);
  assert.equal(input(f).length, 0);
});

for (const membershipChange of ["joined tab", "repeated hint", "single hint"]) {
  test(`a guarded press rechecks the group after a ${membershipChange} during the frame read`, async t => {
    const { f, run } = await checkedPress();
    t.after(() => f.agent.popupNavigationRules.active?.close());
    new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent).listen();
    const group = f.tabs.groups.latest();
    const joining = { id: 3, windowId: group.windowId, groupId: -1 };
    f.chrome.tabData.set(3, joining);
    const query = f.chrome.tabs.query;
    let queries = 0;
    let hints = 0;
    let queriesAtPress;
    f.chrome.tabs.query = options => {
      if (options.groupId === group.id && options.windowId === undefined) queries++;
      return query(options);
    };
    const send = f.chrome.debugger.sendCommand;
    f.chrome.debugger.sendCommand = (target, method, params) => {
      if (method === "Page.getFrameTree" && queries === hints + 1
          && hints < (membershipChange === "repeated hint" ? 2 : 1)) {
        hints++;
        if (membershipChange === "joined tab") joining.groupId = group.id;
        f.chrome.tabs.onMoved.emit(3, { windowId: group.windowId });
      }
      if (method === press.method && params.type === "mousePressed") queriesAtPress = queries;
      return send(target, method, params);
    };
    const pending = run({ navigation_guard: guardPolicy() });
    if (membershipChange === "single hint") {
      await pending;
      assert.equal(queriesAtPress, 2, "the group was queried again before the press");
    } else {
      await assert.rejects(pending, error => error.reason === "interaction_epoch_changed" && error.detail.input_dispatched !== true);
      assert.equal(queries, 2, "a press may repeat the live query only once after a hint");
      assert.equal(input(f).length, 0, "no press or owed release");
    }
    assert.equal(hints, membershipChange === "repeated hint" ? 2 : 1);
  });
}

test("a row fallback refuses a direct registered listener on an intermediate ancestor", async () => {
  const { f, run } = await checkedPress({ row: true, listener: true });
  await assert.rejects(run(), error => error.reason === "element_intercepted" && error.detail.input_dispatched !== true);
  assert.equal(input(f).length, 0);
});

test("a passive row press sends the fractional point immediately after the final hit", async () => {
  const { seen, run } = await checkedPress({ row: true });
  await run();
  const pressIndex = seen.findIndex(({ method, params }) => method === press.method && params.type === "mousePressed");
  assert(pressIndex > 0);
  assert.deepEqual(seen.filter(({ method }) => method === "DOMDebugger.getEventListeners").map(({ params }) => params.objectId), ["node-7", "node-8"]);
  assert.equal(seen[pressIndex - 1].method, "Runtime.callFunctionOn");
  assert.deepEqual(seen[pressIndex - 1].params.arguments, [{ value: 10.25 }, { value: 20.125 }, { objectId: "node-8" }, { objectId: "node-9" }]);
  const { timestamp, ...params } = seen[pressIndex].params;
  assert.ok(Number.isFinite(timestamp));
  assert.deepEqual(params, { ...press.params, x: 10.25, y: 20.125 });
});
