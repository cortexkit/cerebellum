import assert from "node:assert/strict";
import { test } from "node:test";
import { runInNewContext } from "node:vm";
import { DECLARATIONS } from "./functions-fixture.mjs";
import { classifyCommand, verifyRuntime } from "../commands.mjs";
import { CHOOSE_OPTION } from "../runtime-functions.mjs";
import { setup } from "./harness.mjs";

function fixture({ multiple = false, disabled = "" } = {}) {
  const events = [];
  const select = {
    multiple, disabled: disabled === "select", options: [], isConnected: true,
    dispatchEvent(event) {
      events.push([event.type, event.bubbles]);
      if (event.type === "change") this.onchange?.();
    },
    get selectedIndex() { return this.options.findIndex(option => option.selected); },
    get value() { return this.options.find(option => option.selected)?.value ?? ""; },
  };
  class HTMLOptionElement {
    #selected;
    constructor(value, selected) { this.value = value; this.#selected = selected; this.disabled = disabled === "option"; }
    get selected() { return this.#selected; }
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
  const choose = runInNewContext(`(${CHOOSE_OPTION})`, { HTMLOptionElement, Event });
  return { choose, option, first, select, events };
}

test("caller Runtime plans cannot invoke native option selection in the page world", async () => {
  const command = { method: "Runtime.callFunctionOn", params: { objectId: "option", functionDeclaration: DECLARATIONS.CHOOSE_OPTION, returnByValue: true } };
  await assert.rejects(verifyRuntime(command), { reason: "unsupported_cdp_method" });
});

const selectionCommand = {
  method: "Extension.chooseNativeOption", frame_id: "root", session_id: "root", loader_id: "loader",
  params: { backendNodeId: 31 },
};

test("native option commands are input and require a scoped backend node id", () => {
  assert.equal(classifyCommand(selectionCommand), "input");
  for (const command of [
    { ...selectionCommand, frame_id: undefined },
    { ...selectionCommand, params: { backendNodeId: 0 } },
    { ...selectionCommand, params: { backendNodeId: 31, executionContextId: 1 } },
    { ...selectionCommand, params: { backendNodeId: 31, functionDeclaration: CHOOSE_OPTION } },
  ]) assert.throws(() => classifyCommand(command), { reason: "invalid_command" });
});

test("native option helper reports the selected value after input then change", () => {
  const f = fixture();
  const result = f.choose.call(f.option);
  assert.equal(result.value, "mac");
  assert.equal(result.selectedIndex, 1);
  assert.deepEqual(f.events, [["input", true], ["change", true]]);
});

test("handed-over selection uses native state even when the page wrapper disagrees", async () => {
  const browser = await setup();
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
        assert.equal(params.backendNodeId, 31);
        return { object: { objectId: params.executionContextId === 42 ? "isolated-option" : "page-option" } };
      case "Runtime.callFunctionOn":
        assert.equal(params.functionDeclaration, CHOOSE_OPTION);
        return { result: { value: params.objectId === "isolated-option" ? native.choose.call(native.option) : pageWorldValue } };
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
  assert.equal(f.choose.call(f.option).selectionConfirmed, true);
  assert.equal(f.first.selected, true);
  assert.equal(f.option.selected, true);
  assert.equal(f.choose.call(f.option).selectionConfirmed, true);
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
  const result = f.choose.call(f.option);
  assert.deepEqual(f.events, [["input", true], ["change", true]]);
  assert.equal(f.select.value, "ios");
  assert.equal(result.selectionConfirmed, false);
  assert.equal(Object.hasOwn(result, "value"), false);
});

test("native option selection is unconfirmed when the handler removes the option", () => {
  const f = fixture({ multiple: true });
  f.select.onchange = () => f.select.options.pop();
  assert.equal(f.choose.call(f.option).selectionConfirmed, false);
  assert.equal(f.option.selected, true);
});

test("native option pin refuses non-options, orphan options and disabled controls", () => {
  const f = fixture();
  assert.throws(() => f.choose.call({}), /target is not an option/);
  f.option.closest = () => null;
  assert.throws(() => f.choose.call(f.option), /option has no select/);
  for (const disabled of ["option", "select", "optgroup"]) {
    const f = fixture({ disabled });
    assert.throws(() => f.choose.call(f.option), /is disabled/);
    assert.equal(f.option.selected, false);
    assert.deepEqual(f.events, []);
  }
});
