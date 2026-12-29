import assert from "node:assert/strict";
import { test } from "node:test";
import { classifyCommand } from "../commands.mjs";
import { ExtensionContexts } from "../edit-text.mjs";
import { validatePlan } from "../agent.mjs";
import { EXTENSION_REVISION } from "../revision.mjs";
import { editPage, LONG_TEXT } from "./edit-page.mjs";
import { guardPolicy, route, setup } from "./harness.mjs";

const URL = "https://example.com/form";
const WORLD = 77;
const NODE = 31;
const scope = { frame_id: "root", loader_id: "loader", session_id: "root" };
const focus = (at = scope) => ({ method: "Emulation.setFocusEmulationEnabled", params: { enabled: true }, ...at });
const editCommand = (params = {}, at = scope) => ({ method: "Extension.editText", params: { backendNodeId: NODE, text: "new", replace: false, ...params }, ...at });
const world = (fields = {}) => ({ id: WORLD, origin: "chrome-extension://test-extension", name: "Page's own name", auxData: { isDefault: false, type: "isolated", frameId: "root", ...fields.auxData }, ...fields.top });

// The whole plan on Chrome's side is a stand-in: `on` can answer a command, and
// `worlds` are the contexts that Chrome reports after Runtime.enable.
async function fixture({ tag = "textarea", attributes = {}, worlds = [world()], reported = "before", contract = EXTENSION_REVISION, child = false } = {}) {
  const page = editPage();
  const field = page.field(tag, attributes);
  const f = await setup({ pageGlobals: page.globals });
  f.agent.contract.named(contract);
  f.chrome.tabData.get(2).url = URL;
  if (child) {
    f.chrome.embed(2, 4, "https://child.example/form");
    await f.epochs.install(2, 4);
  }
  const frameId = child ? 4 : 0;
  page.trusted = event => f.chrome.input(2, event, frameId);
  const at = child ? { frame_id: "child", loader_id: "child-loader", session_id: "child" } : scope;
  const events = f.chrome.debugger.onEvent;
  const send = f.chrome.debugger.sendCommand;
  const enabled = new Set();
  let on = {};
  f.chrome.debugger.sendCommand = async function (target, method, params) {
    const reply = await send.call(f.chrome.debugger, target, method, params);
    const answer = await on[method]?.(params, target);
    if (answer !== undefined) return answer;
    if (method === "Target.setAutoAttach" && child && !target.sessionId && !f.agent.childAttached) {
      f.agent.childAttached = true;
      this.attachChild(target, "session-1", { targetId: "child", type: "iframe" });
    }
    if (method === "Page.getFrameTree" && target.sessionId) return { frameTree: { frame: { id: "child", loaderId: "child-loader", parentId: "root", url: "https://child.example/form" } } };
    if (method === "Runtime.enable" && !enabled.has(target.sessionId) && !!target.sessionId === child) {
      enabled.add(target.sessionId);
      const report = () => { for (const context of worlds) events.emit(target, "Runtime.executionContextCreated", { context }); };
      if (reported === "before") report(); else setTimeout(report, reported);
    }
    if (method === "DOM.resolveNode") {
      assert.equal(params.backendNodeId, NODE);
      return { object: { objectId: `field-in-${params.executionContextId}` } };
    }
    if (method === "Runtime.callFunctionOn") {
      const value = f.chrome.sentinels.get(`2:${frameId}`).call(params.functionDeclaration, field, ...(params.arguments ?? []).map(({ value }) => value));
      return { result: { value } };
    }
    return reply;
  };
  const fresh = await f.fresh();
  f.chrome.calls.length = 0;
  enabled.clear();
  delete f.agent.childAttached;
  const plan = (commands, fields = {}) => ({ ...f.cdp(commands), interaction_epoch: fresh.interaction_epoch,
    navigation_guard: guardPolicy({ settle: { ms: 100, quiet_ms: 5 } }), ...fields });
  // Runs a plan and says with what `input_dispatched` it would be answered.
  const run = async command => {
    let state;
    try {
      state = await f.agent.prepare(route, command, f.agent.connectionEpoch);
      try { return { reply: await f.agent.execute(state), input: state.input }; } finally { await f.agent.finish(state); }
    } catch (error) { return { error, input: state?.input ?? false }; }
  };
  const edit = (params, answers = {}) => { on = answers; return run(plan([focus(at), editCommand(params, at)])); };
  const edits = () => f.chrome.calls.filter(([, , method, params]) => method === "Runtime.callFunctionOn" && params.functionDeclaration.startsWith("function checkedEdit"));
  return { ...f, page, field, plan, run, edit, edits, at, set on(value) { on = value; } };
}

const value = ({ reply }) => reply?.results[1].result.result.value;

test("a long text is entered with one Chrome command in this extension's own world", async () => {
  for (const [tag, attributes] of [["textarea", {}], ["div", { contenteditable: "true" }]]) {
    const f = await fixture({ tag, attributes });
    const outcome = await f.edit({ text: LONG_TEXT });
    assert.equal(value(outcome), "verified", String(outcome.error));
    assert.equal(outcome.input, true);
    assert.equal(f.page.read(f.field), LONG_TEXT);
    assert.equal(f.page.commands, 1);
    assert.equal(f.edits().length, 1);
    const [, target, , params] = f.edits()[0];
    assert.deepEqual(target, { tabId: 2 });
    assert.equal(params.objectId, `field-in-${WORLD}`);
    assert.deepEqual(params.arguments.slice(0, 2), [{ value: LONG_TEXT }, { value: false }]);
    assert.equal(params.functionDeclaration.includes("abcdefghij"), false);
    assert.equal(JSON.stringify(outcome.reply).includes("abcdefghij"), false, "the reply has no text");
    assert.equal(f.chrome.calls.filter(call => JSON.stringify(call).includes("abcdefghij")).length, 1, "only the argument holds the text");
    assert.equal(f.chrome.calls.some(([name, , method]) => name === "cdp" && method.startsWith("Input.")), false, "no key is sent");
    assert.equal(f.epochs.record(2).epoch, outcome.reply.interaction_epoch);
    f.chrome.input(2, { type: "keydown" });
    assert.equal(await f.epochs.sample(2), outcome.reply.interaction_epoch + 1, "the next key is the person's");
  }
});

test("a field in a cross-origin frame is edited through that frame's session and world", async () => {
  const f = await fixture({ child: true, worlds: [world({ auxData: { frameId: "child" } })] });
  const outcome = await f.edit({ text: "in the frame\nline" });
  assert.equal(value(outcome), "verified", String(outcome.error));
  assert.equal(f.edits()[0][1].sessionId, "session-1");
  assert.equal(f.field.value, "in the frame\nline");
});

test("Chrome's late report of the world is waited for, a missing or doubtful one stops the plan", async () => {
  const late = await fixture({ reported: 40 });
  assert.equal(value(await late.edit()), "verified");
  for (const [name, worlds] of Object.entries({
    none: [],
    "the page's own": [world({ auxData: { isDefault: true, type: "default" } })],
    "an isolated world by name only": [world({ top: { name: "test-extension", origin: "https://example.com" } })],
    "another extension's": [world({ top: { origin: "chrome-extension://other-extension" } })],
    "a longer origin": [world({ top: { origin: "chrome-extension://test-extension.example" } })],
    "another frame's": [world({ auxData: { frameId: "other" } })],
    two: [world(), world({ top: { id: WORLD + 1 } })],
  })) {
    const f = await fixture({ worlds });
    const outcome = await f.edit();
    assert.equal(outcome.error?.reason, "observer_unavailable", name);
    assert.equal(outcome.input, false, name);
    assert.deepEqual([f.field.value, f.edits().length], ["", 0], name);
  }
});

test("a world that ends before the edit isn't used", async () => {
  for (const [method, params] of [["Runtime.executionContextDestroyed", { executionContextId: WORLD }], ["Runtime.executionContextsCleared", {}]]) {
    const f = await fixture();
    const outcome = await f.edit({}, { "DOM.resolveNode": () => { f.chrome.debugger.onEvent.emit({ tabId: 2 }, method, params); } });
    assert.equal(outcome.error?.reason, "observer_unavailable", method);
    assert.deepEqual([outcome.input, f.edits().length], [false, 0]);
  }
});

test("worlds are kept by session and forgotten with it", () => {
  const contexts = new ExtensionContexts("test-extension");
  const created = (sessionId, fields) => contexts.note({ tabId: 2, sessionId }, "Runtime.executionContextCreated", { context: world(fields) });
  created(undefined);
  created("a", { top: { id: 5, origin: "chrome-extension://test-extension/" } });
  assert.equal(contexts.find({}, "root"), WORLD);
  assert.equal(contexts.find({ sessionId: "a" }, "root"), 5);
  contexts.note({ sessionId: "a" }, "Runtime.executionContextDestroyed", { executionContextId: WORLD });
  assert.equal(contexts.find({}, "root"), WORLD, "another session's number is another world");
  contexts.forget("a");
  assert.equal(contexts.find({ sessionId: "a" }, "root"), undefined);
  contexts.clear();
  assert.equal(contexts.find({}, "root"), undefined);
});

test("the person's input before the edit stops it, and nothing is written", async () => {
  const f = await fixture();
  const outcome = await f.edit({}, { "DOM.resolveNode": () => { f.chrome.input(2, { type: "keydown" }); } });
  assert.equal(outcome.error?.reason, "interaction_epoch_changed");
  // The function in the page can see the key before the worker does.
  assert.deepEqual([outcome.input, f.page.offered.length, f.page.commands, f.field.value], [false, 0, 0, ""]);
});

test("input that only the page's observer has seen yet stops the edit too", async () => {
  const f = await fixture();
  const outcome = await f.edit({}, { "Runtime.callFunctionOn": params => {
    // The worker learns of it only from the next sample.
    if (!params.functionDeclaration.startsWith("function checkedEdit")) return undefined;
    const observe = f.chrome.runtime.onMessage.emit;
    f.chrome.runtime.onMessage.emit = () => {};
    f.chrome.input(2, { type: "keydown" });
    f.chrome.runtime.onMessage.emit = observe;
    return undefined;
  } });
  assert.equal(outcome.error?.reason, "interaction_epoch_changed");
  assert.deepEqual([outcome.input, f.field.value, f.page.commands], [false, "", 0]);
});

test("a stop is told apart from an edit that may have happened", async () => {
  const protectedField = await fixture({ attributes: { autocomplete: "cc-number" } });
  const stopped = await protectedField.edit();
  assert.deepEqual([value(stopped), stopped.input, protectedField.field.value, protectedField.page.offered.length], ["stopped", false, "", 0]);

  // A page that refuses the text has it all the same, and may write it later.
  const refused = await fixture();
  refused.field.listen("beforeinput", event => {
    event.preventDefault();
    setTimeout(() => { refused.field.value = event.data; });
  });
  const open = await refused.edit({ text: "private words" });
  assert.deepEqual([value(open), open.input], ["unconfirmed", true]);
  assert.equal(JSON.stringify(open.reply).includes("private words"), false);
  assert.deepEqual([refused.field.value, refused.page.offered.length, refused.page.commands], ["private words", 1, 0]);
  assert.equal(refused.chrome.calls.some(([name, , method]) => name === "cdp" && method.startsWith("Input.")), false);

  const changed = await fixture();
  changed.field.listen("input", () => { changed.field.value = "the page's own"; });
  const unconfirmed = await changed.edit();
  assert.deepEqual([value(unconfirmed), unconfirmed.input], ["unconfirmed", true]);
  assert.equal(JSON.stringify(unconfirmed.reply).includes("own"), false);
  for (const f of [protectedField, refused, changed]) assert.equal(f.edits().length, 1);
});

test("a field that can't take the text says why, and nothing counts as sent", async () => {
  for (const [attributes, word] of [[{ maxlength: "2" }, "too_long"], [{ readonly: "" }, "not_writable"], [{ disabled: "" }, "not_writable"]]) {
    const f = await fixture({ attributes });
    const outcome = await f.edit({ text: "private words" });
    assert.deepEqual([value(outcome), outcome.input], [word, false], String(outcome.error));
    assert.deepEqual(Object.keys(outcome.reply.results[1].result.result), ["value"], "no length or other detail");
    assert.equal(JSON.stringify(outcome.reply).includes("private words"), false);
    assert.deepEqual([f.edits().length, f.field.value, f.page.offered.length, f.page.commands], [1, "", 0, 0]);
    assert.equal(f.chrome.calls.some(([name, , method]) => name === "cdp" && method.startsWith("Input.")), false);
  }
});

test("an answer that isn't the function's own means an unknown outcome, never a second edit", async () => {
  const answers = {
    "an exception": () => ({ exceptionDetails: { text: "Uncaught private text" }, result: { value: "verified" } }),
    "another word": () => ({ result: { value: "ok" } }),
    "an object": () => ({ result: { value: { status: "verified" } } }),
    "no value": () => ({ result: {} }),
    "no result": () => ({}),
    "a lost world": () => { throw new Error("Cannot find context with specified id"); },
  };
  for (const [name, answer] of Object.entries(answers)) {
    const f = await fixture();
    const outcome = await f.edit({}, { "Runtime.callFunctionOn": params => params.functionDeclaration.startsWith("function checkedEdit") ? answer() : undefined });
    assert.deepEqual([value(outcome), outcome.input, f.edits().length], ["unconfirmed", true, 1], name);
    assert.equal(JSON.stringify(outcome.reply).includes("private"), false);
  }
});

test("focus that leaves right after the edit refuses the plan as sent", async () => {
  const f = await fixture();
  const outcome = await f.edit({}, { "Page.createIsolatedWorld": () => { if (f.edits().length) f.page.document.activeElement = null; } });
  assert.equal(outcome.error?.reason, "type_focus_not_ready");
  assert.deepEqual([outcome.input, f.field.value, f.edits().length], [true, "new", 1]);
});

test("a cancelled call or a returned tab during the edit counts as sent, and before it as not sent", async () => {
  for (const end of [f => { for (const state of f.agent.active) state.cancelled = true; }, async f => { await f.chrome.tabs.ungroup(2); }]) {
    for (const [method, input, edits] of [["DOM.resolveNode", false, 0], ["Runtime.callFunctionOn", true, 1]]) {
      const f = await fixture();
      let ended = false;
      const outcome = await f.edit({}, { [method]: async () => { if (!ended) await end(f); ended = true; } });
      // After the edit, the focus can't be confirmed any more either.
      assert.ok(["cancelled", "tab_not_in_agent_group", ...input ? ["type_focus_not_ready"] : []].includes(outcome.error?.reason), String(outcome.error));
      assert.deepEqual([outcome.input, f.edits().length], [input, edits], method);
    }
  }
});

test("a field that needs keys keeps the attachment, and the keys follow on it", async () => {
  const f = await fixture({ attributes: { class: "cm-editor" } });
  const begin = await f.run(f.plan([focus()], { focus_hold: "begin" }));
  assert.equal(begin.error, undefined);
  const outcome = await f.run(f.plan([focus(), editCommand()], { focus_hold: "keep" }));
  assert.deepEqual([value(outcome), outcome.input, f.page.offered.length, f.field.value], ["unsupported", false, 0, ""]);
  const keys = { method: "Input.dispatchKeyEvent", params: { type: "char", text: "n", focusBackendNodeId: NODE }, ...scope };
  const typed = await f.run(f.plan([focus(), keys], { focus_hold: "end" }));
  assert.equal(typed.error, undefined);
  assert.equal(f.chrome.calls.filter(([name]) => name === "attach").length, 1);
  assert.equal(f.chrome.calls.filter(([, , method]) => method === "Input.dispatchKeyEvent").length, 1);
});

test("the world found by an earlier plan of the call still serves the edit", async () => {
  // Chrome reports the worlds of a session once, however often it's enabled.
  const f = await fixture();
  await f.run(f.plan([focus()], { focus_hold: "begin" }));
  await f.run(f.plan([focus(), { method: "Extension.hasFocus", params: { backendNodeId: NODE }, ...scope }], { focus_hold: "keep" }));
  assert.equal(value(await f.run(f.plan([focus(), editCommand()], { focus_hold: "end" }))), "verified");
});

test("an edit takes exactly a field, a plain text and a choice", () => {
  assert.equal(classifyCommand(editCommand()), "input");
  assert.equal(classifyCommand(editCommand({ text: "né 👩‍👩‍👧\n中", replace: true })), "input");
  for (const command of [
    ...[0, -1, 1.5, 2 ** 53, "31", { $result: 0, path: [] }, undefined].map(backendNodeId => editCommand({ backendNodeId })),
    ...["", "a\tb", "a\r\nb", "a\u0000", "\uD83D", 5, null, undefined, { $result: 0, path: [] }, "x".repeat(10001)].map(text => editCommand({ text })),
    ...[undefined, null, 1, "true"].map(replace => editCommand({ replace })),
    ...["objectId", "executionContextId", "functionDeclaration", "expression", "selector", "world"].map(name => editCommand({ [name]: "x" })),
    { ...editCommand(), params: { backendNodeId: NODE, text: "new" } },
    ...["frame_id", "loader_id", "session_id"].map(key => ({ ...editCommand(), [key]: undefined })),
  ]) assert.throws(() => classifyCommand(command), { reason: "invalid_command" }, JSON.stringify(command));
});

test("only focus emulation may share the plan of an edit", () => {
  const guarded = { navigation_guard: guardPolicy(), interaction_epoch: 1, observer_continuity: 0 };
  const plan = (commands, fields = {}) => ({ version: 2, action: "cdp", tab: "t-aaaaaaaa", commands, ...guarded, ...fields });
  assert.ok(validatePlan(plan([focus(), editCommand()])));
  const enter = { type: "keyDown", key: "Enter", code: "Enter", focusBackendNodeId: NODE };
  for (const bad of [
    plan([editCommand()]),
    plan([editCommand(), focus()]),
    plan([focus(), editCommand(), editCommand()]),
    plan([{ method: "DOM.focus", params: { backendNodeId: NODE }, ...scope }, editCommand()]),
    plan([focus(), editCommand(), { method: "Input.dispatchKeyEvent", params: enter, ...scope }]),
    plan([{ method: focus().method, params: focus().params }, editCommand()]),
    plan([focus({ ...scope, frame_id: "other" }), editCommand()]),
    plan([focus(), editCommand()], { interaction_epoch: undefined }),
    plan([focus(), editCommand()], { observer_continuity: undefined }),
    { ...plan([focus(), editCommand()]), navigation_guard: undefined },
  ]) assert.throws(() => validatePlan(bad), { reason: "invalid_command" }, JSON.stringify(bad.commands));
});

test("a service of an older contract gets the refusal it always got", async () => {
  assert.throws(() => classifyCommand(editCommand(), true, true, false), { reason: "unsupported_cdp_method" });
  for (const contract of [40, 43, 45]) {
    const f = await fixture({ contract });
    const outcome = await f.edit();
    assert.equal(outcome.error?.reason, "unsupported_cdp_method", String(contract));
    assert.deepEqual([outcome.input, f.edits().length], [false, 0]);
    assert.equal(f.chrome.calls.some(([name]) => name === "attach"), false, "refused before attaching");
  }
});
