import assert from "node:assert/strict";
import { test } from "node:test";
import { runInNewContext } from "node:vm";
import { DECLARATIONS } from "./functions-fixture.mjs";
import { classifyCommand, verifyRuntime } from "../commands.mjs";
import { CHOOSE_OPTION, LABELLED_CHOOSE_OPTION, LEGACY_CHOOSE_OPTION } from "../runtime-functions.mjs";
import { route, setup } from "./harness.mjs";

function fixture({ multiple = false, disabled = "" } = {}) {
  const events = [];
  class HTMLSelectElement {
    multiple = multiple;
    disabled = disabled === "select";
    options = [];
    isConnected = true;
    dispatchEvent(event) {
      events.push([event.type, event.bubbles]);
      if (event.type === "change") this.onchange?.();
    }
    get selectedIndex() { return this.options.findIndex(option => option.selected); }
    get value() { return this.options.find(option => option.selected)?.value ?? ""; }
  }
  const select = new HTMLSelectElement();
  class HTMLOptionElement {
    #selected;
    constructor(value, selected) { this.value = value; this.#selected = selected; this.disabled = disabled === "option"; }
    get selected() { return this.#selected; }
    getAttribute(name) { return name === "label" ? this.label ?? null : null; }
    set selected(selected) {
      if (selected && !multiple) {
        for (const option of select.options) option.#selected = false;
      }
      this.#selected = selected;
    }
    closest(tag) { return tag === "select" ? select : { disabled: disabled === "optgroup" }; }
  }
  class Event {
    constructor(type, options) { this.type = type; this.bubbles = options.bubbles; }
  }
  const first = new HTMLOptionElement("ios", multiple);
  const option = new HTMLOptionElement("mac", false);
  select.options = [first, option];
  const choose = runInNewContext(`(${CHOOSE_OPTION})`, { HTMLSelectElement, HTMLOptionElement, Event });
  const chooseLabelled = runInNewContext(`(${LABELLED_CHOOSE_OPTION})`, { HTMLSelectElement, HTMLOptionElement, Event });
  return { choose, chooseLabelled, option, first, select, events };
}

test("caller Runtime plans cannot invoke native option selection in the page world", async () => {
  for (const functionDeclaration of [DECLARATIONS.CHOOSE_OPTION, LEGACY_CHOOSE_OPTION, LABELLED_CHOOSE_OPTION]) {
    const command = { method: "Runtime.callFunctionOn", params: { objectId: "option", functionDeclaration, returnByValue: true } };
    await assert.rejects(verifyRuntime(command), { reason: "unsupported_cdp_method" });
  }
});

const selectionCommand = {
  method: "Extension.chooseNativeOption", frame_id: "root", session_id: "root", loader_id: "loader",
  params: { backendNodeId: 31, selectBackendNodeId: 30 },
};
const labelledCommand = { ...selectionCommand, params: { ...selectionCommand.params, optionLabel: "Size 42" } };

test("native option commands are input and require both scoped backend node ids", () => {
  assert.equal(classifyCommand(labelledCommand), "input");
  for (const command of [
    { ...labelledCommand, frame_id: undefined },
    selectionCommand,
    { ...labelledCommand, params: { ...labelledCommand.params, backendNodeId: 0 } },
    { ...labelledCommand, params: { ...labelledCommand.params, selectBackendNodeId: 31 } },
    { ...labelledCommand, params: { ...labelledCommand.params, executionContextId: 1 } },
    { ...labelledCommand, params: { ...labelledCommand.params, functionDeclaration: CHOOSE_OPTION } },
  ]) assert.throws(() => classifyCommand(command), { reason: "invalid_command" });
});

test("only an older negotiated contract accepts the legacy option command", () => {
  const legacy = { ...selectionCommand, params: { backendNodeId: 31 } };
  assert.equal(classifyCommand(legacy, false), "input");
  assert.throws(() => classifyCommand(legacy, true), { reason: "invalid_command" });
  assert.throws(() => classifyCommand(selectionCommand, false), { reason: "invalid_command" });
  assert.equal(classifyCommand(selectionCommand, true, false), "input");
  assert.throws(() => classifyCommand(labelledCommand, true, false), { reason: "invalid_command" });
});

test("revision 45 confirms the option's label in the selection step before any event", async () => {
  const browser = await setup();
  browser.agent.contract.named(45);
  const url = "https://example.com/";
  browser.chrome.tabData.get(2).url = url;
  browser.chrome.webNavigation.getAllFrames = async () => [{ frameId: 0, parentFrameId: -1, url }];
  const fresh = await browser.fresh();
  const f = fixture();
  f.first.selected = true;
  f.option.text = "Size 42";
  const send = browser.chrome.debugger.sendCommand;
  browser.chrome.debugger.sendCommand = async (target, method, params) => {
    if (method === "Page.createIsolatedWorld") return { executionContextId: 42 };
    if (method === "DOM.resolveNode") {
      assert.equal(params.executionContextId, 42);
      return { object: { objectId: params.backendNodeId === 31 ? "option" : "select" } };
    }
    if (method === "Runtime.callFunctionOn") {
      assert.equal(params.functionDeclaration, LABELLED_CHOOSE_OPTION);
      assert.deepEqual(params.arguments, [{ objectId: "select" }, { value: "Size 42" }]);
      f.option.text = "Size 43";
      return { result: { value: f.chooseLabelled.call(f.option, f.select, params.arguments[1].value) } };
    }
    return send(target, method, params);
  };
  const plan = { ...browser.cdp([labelledCommand]), interaction_epoch: fresh.interaction_epoch };
  const state = await browser.agent.prepare(route, plan, browser.agent.connectionEpoch);
  let reply;
  try {
    reply = await browser.agent.execute(state);
    assert.equal(state.input, false);
  } finally {
    await browser.agent.finish(state);
  }
  assert.equal(reply.results[0].result.result.value.optionLabelChanged, true);
  assert.equal(reply.results[0].result.result.value.optionLabel, "Size 43");
  assert.equal(f.select.value, "ios");
  assert.deepEqual(f.events, []);
});

test("native option ignores only HTML whitespace, not the number in its label", () => {
  const f = fixture();
  f.option.text = "Unlabelled option text";
  f.option.label = " Size\t42\n";
  assert.equal(f.chooseLabelled.call(f.option, f.select, "Size 41").optionLabelChanged, true);
  assert.equal(f.chooseLabelled.call(f.option, f.select, "Size 42").selectionConfirmed, true);
  assert.deepEqual(f.events, [["input", true], ["change", true]]);
});

test("native option helper reports the selected value after input then change", () => {
  const f = fixture();
  const result = f.choose.call(f.option, f.select);
  assert.equal(result.value, "mac");
  assert.equal(result.selectedIndex, 1);
  assert.deepEqual(f.events, [["input", true], ["change", true]]);
});

test("handed-over selection uses native state even when the page wrapper disagrees", async () => {
  const browser = await setup();
  browser.agent.contract.named(43);
  const url = "https://example.com/";
  browser.chrome.tabData.get(2).url = url;
  browser.chrome.webNavigation.getAllFrames = async () => [{ frameId: 0, parentFrameId: -1, url }];
  const fresh = await browser.fresh();
  const native = fixture();
  native.first.selected = true;
  native.select.onchange = () => { native.first.selected = true; };
  const pageWorldValue = { selectionConfirmed: true, value: "mac", selectedIndex: 1 };
  const send = browser.chrome.debugger.sendCommand;
  browser.chrome.debugger.sendCommand = async (target, method, params) => {
    switch (method) {
      case "Page.createIsolatedWorld":
        assert.deepEqual(target, { tabId: 2 });
        assert.equal(params.frameId, "root");
        assert.equal(Object.keys(params).length, 2);
        return { executionContextId: 42 };
      case "DOM.resolveNode":
        assert.equal(params.executionContextId, 42);
        assert.ok([30, 31].includes(params.backendNodeId));
        return { object: { objectId: params.backendNodeId === 31 ? "isolated-option" : "isolated-select" } };
      case "Runtime.callFunctionOn":
        assert.equal(params.functionDeclaration, CHOOSE_OPTION);
        assert.deepEqual(params.arguments, [{ objectId: "isolated-select" }]);
        return { result: { value: params.objectId === "isolated-option" ? native.choose.call(native.option, native.select) : pageWorldValue } };
      default:
        return send(target, method, params);
    }
  };
  const reply = await browser.run({ ...browser.cdp([selectionCommand]), interaction_epoch: fresh.interaction_epoch });
  assert.equal(native.select.value, "ios");
  assert.deepEqual(native.events, [["input", true], ["change", true]]);
  assert.equal(reply.results[0].result.result.value.selectionConfirmed, false);
});

test("native multiple selection toggles only the addressed option", () => {
  const f = fixture({ multiple: true });
  assert.equal(f.choose.call(f.option, f.select).selectionConfirmed, true);
  assert.equal(f.first.selected, true);
  assert.equal(f.option.selected, true);
  assert.equal(f.choose.call(f.option, f.select).selectionConfirmed, true);
  assert.equal(f.first.selected, true);
  assert.equal(f.option.selected, false);
});

test("native option selection is unconfirmed when a change handler restores the old option", () => {
  const f = fixture();
  f.first.selected = true;
  f.select.onchange = () => {
    assert.equal(f.select.value, "mac");
    f.first.selected = true;
  };
  const result = f.choose.call(f.option, f.select);
  assert.deepEqual(f.events, [["input", true], ["change", true]]);
  assert.equal(f.select.value, "ios");
  assert.equal(result.selectionConfirmed, false);
  assert.equal(Object.hasOwn(result, "value"), false);
});

test("native option selection is unconfirmed when the handler removes the option", () => {
  const f = fixture({ multiple: true });
  f.select.onchange = () => f.select.options.pop();
  assert.equal(f.choose.call(f.option, f.select).selectionConfirmed, false);
  assert.equal(f.option.selected, true);
});

test("native option pin refuses non-options, orphan options and disabled controls", () => {
  const f = fixture();
  assert.throws(() => f.choose.call({}, f.select), /target is not an option/);
  f.option.closest = () => null;
  assert.throws(() => f.choose.call(f.option, f.select), /option is not in the approved select/);
  for (const disabled of ["option", "select", "optgroup"]) {
    const f = fixture({ disabled });
    assert.throws(() => f.choose.call(f.option, f.select), /is disabled/);
    assert.equal(f.option.selected, false);
    assert.deepEqual(f.events, []);
  }
});

test("native selection refuses a different select before it writes or dispatches events", () => {
  const f = fixture();
  const other = new f.select.constructor();
  other.options = [f.option];
  f.select.options.pop();
  f.option.closest = tag => tag === "select" ? other : null;
  assert.throws(() => f.choose.call(f.option, f.select), /option is not in the approved select/);
  assert.equal(f.option.selected, false);
  assert.deepEqual(f.events, []);
});
