import test from "node:test";
import assert from "node:assert/strict";
import { runInNewContext } from "node:vm";
import { ELEMENT_AT, FrameGeometry, transformPoint } from "../frame-geometry.mjs";
import { classifyCommand } from "../commands.mjs";
import { fakeChrome } from "./fake-chrome.mjs";

const geometry = { quad: [100, 50, 500, 50, 500, 250, 100, 250], width: 200, height: 100 };
test("frame geometry converts local input to root hit coordinates and back", () => {
  const global = transformPoint({ x: 20, y: 30 }, geometry);
  assert.deepEqual(global, { x: 140, y: 110 });
  assert.deepEqual(transformPoint(global, geometry, true), { x: 20, y: 30 });
  assert.throws(() => transformPoint({ x: 99, y: 60 }, geometry, true), { reason: "point_outside_frame" });
});

test("frame geometry refuses perspective and degenerate quads rather than guessing", () => {
  for (const quad of [[100, 50, 500, 50, 490, 250, 100, 250], Array(8).fill(0)]) {
    assert.throws(() => transformPoint({ x: 20, y: 30 }, { ...geometry, quad }), { reason: "frame_geometry_unavailable" });
  }
});

// The answers of elementFromPoint and elementsFromPoint are the ones of Chrome 158.
test("a hit on text that a web component shows is the slot that shows it", () => {
  const html = {};
  const component = (inner, slot, shown) => {
    const node = { childNodes: [{ nodeType: 1 }, { nodeType: 3, assignedSlot: slot }] };
    node.shadowRoot = { elementFromPoint: () => inner ?? node, elementsFromPoint: () => [...shown ? [shown] : [], node, html] };
    return node;
  };
  const at = node => runInNewContext(`(${ELEMENT_AT})(1, 2)`, { document: { elementFromPoint: () => node } });
  const button = {}, slot = {};
  assert.equal(at(button), button);
  assert.equal(at(null), null);
  assert.equal(at(component(null, slot, button)), slot);
  assert.equal(at(component(button, slot, button)), button, "beside the text");
  const plain = component(null, slot, null);
  assert.equal(at(plain), plain, "the component's own padding");
  const outer = component(component(null, slot, button), {}, button);
  assert.equal(at(outer), slot, "a component in a component");
});

test("frame geometry does not widen the caller runtime or target vocabulary", () => {
  for (const method of ["DOM.getBoxModel", "Page.createIsolatedWorld", "Target.setAutoAttach", "Runtime.evaluate"]) {
    assert.throws(() => classifyCommand({ method, params: {} }), { reason: "unsupported_cdp_method" });
  }
});

function fixture(overlay = false, scroll = 0, sameSession = false) {
  const root = { frame_id: "root", session_id: "root" };
  const child = { frame_id: "child", parent_id: "root", session_id: sameSession ? "root" : "target-child" };
  const calls = [];
  const frames = { state: { tabId: 2 }, sessions: new Map([["target-child", { tabId: 2, sessionId: "fresh-session" }]]),
    async send(target, method, params) {
      calls.push({ target, method, params });
      if (method === "Page.getLayoutMetrics") return { cssVisualViewport: { offsetX: 0, offsetY: 0, pageX: 0, pageY: target.sessionId ? scroll * 2 : scroll, clientWidth: 800, clientHeight: 600 } };
      if (method === "DOM.getFrameOwner") return { backendNodeId: 6 };
      if (method === "DOM.getBoxModel") return { model: { content: geometry.quad } };
      if (method === "Page.createIsolatedWorld") return { executionContextId: params.frameId === "child" ? 13 : 12 };
      if (method === "DOM.resolveNode") return { object: { objectId: "same-attachment-object" } };
      if (method === "Runtime.callFunctionOn") return { result: { value: { width: 200, height: 100 } } };
      if (method === "Runtime.evaluate") return { result: { objectId: params.contextId === 13 ? "child" : "root" } };
      if (method === "DOM.describeNode") return { node: params.objectId === "child"
        ? { backendNodeId: 9, localName: "button" } : overlay ? { backendNodeId: 77, localName: "div" } : { backendNodeId: 6, localName: "iframe" } };
      throw new Error(`unexpected geometry method: ${method}`);
    } };
  return { helper: new FrameGeometry(frames, [root, child]), child, calls };
}

const hitPoints = calls => calls.filter(call => call.method === "Runtime.evaluate").map(call =>
  [call.target.sessionId ?? "root", ...call.params.expression.match(/\)\(([^,]+),([^,]+)\)$/).slice(1).map(Number)]);

test("OOPIF ref hit tests root occlusion before descending with the fractional press point", async () => {
  const f = fixture();
  const hit = await f.helper.hit({ x: 20.25, y: 30.125 }, f.child);
  assert.equal(hit.frameId, "child");
  assert.deepEqual(hit.frame_point, { x: 20.25, y: 30.125 });
  assert.deepEqual(hitPoints(f.calls), [["root", 140.5, 110.25], ["fresh-session", 20.25, 30.125]]);
});

test("an overlay in the root renderer cannot be bypassed by a child ref", async () => {
  const f = fixture(true);
  const hit = await f.helper.hit({ x: 20, y: 30 }, f.child);
  assert.equal(hit.backendNodeId, 77);
  assert.equal(hit.frameId, "root");
  assert.equal(hitPoints(f.calls).length, 1);
});

test("screenshot hit tests return child-local coordinates for subsequent input", async () => {
  const f = fixture();
  const hit = await f.helper.hit({ x: 140, y: 110 });
  assert.equal(hit.frameId, "child");
  assert.deepEqual(hit.frame_point, { x: 20, y: 30 });
});

test("root and child DOM hits use viewport coordinates even when scrolled", async () => {
  const f = fixture(false, 30);
  const hit = await f.helper.hit({ x: 20, y: 30 }, f.child);
  assert.deepEqual(hit.frame_point, { x: 20, y: 30 });
  assert.deepEqual(hitPoints(f.calls), [["root", 140, 110], ["fresh-session", 20, 30]]);
});

test("a same-process iframe hit keeps its parent session's fractional mouse point", async () => {
  const f = fixture(false, 30, true);
  const hit = await f.helper.hit({ x: 140.5, y: 110.25 });
  assert.equal(hit.frameId, "child");
  assert.deepEqual(hit.frame_point, { x: 140.5, y: 110.25 });
  assert.deepEqual(hitPoints(f.calls), [["root", 140.5, 110.25], ["root", 20.25, 30.125]]);
});

test("point and ref hit tests preserve an omitted child's ambiguity refusal", async () => {
  for (const scoped of [false, true]) {
    const f = fixture();
    f.child.unreadable_reason = "ambiguous";
    await assert.rejects(f.helper.hit(scoped ? { x: 20, y: 30 } : { x: 140, y: 110 }, scoped ? f.child : null), { reason: "frame_ambiguous" });
    assert(!f.calls.some(call => call.target.sessionId));
  }
});

test("background tab hits use CSS viewport bounds without adding document scroll", async () => {
  const chrome = fakeChrome();
  assert.equal(chrome.tabData.get(2).active, false);
  const root = { frame_id: "root", session_id: "root" };
  const calls = [];
  const frames = { state: { tabId: 2 }, sessions: new Map(), async send(target, method, params) {
    calls.push({ target, method, params });
    assert.deepEqual(target, { tabId: 2 });
    if (method === "Page.getLayoutMetrics") return {
      layoutViewport: { clientWidth: 1200, clientHeight: 800, pageX: 0, pageY: 1800 },
      visualViewport: { clientWidth: 1200, clientHeight: 800, offsetX: 0, offsetY: 0, pageX: 0, pageY: 1800 },
      cssLayoutViewport: { clientWidth: 600, clientHeight: 400, pageX: 0, pageY: 900 },
      cssVisualViewport: { clientWidth: 600, clientHeight: 400, offsetX: 0, offsetY: 0, pageX: 0, pageY: 900, scale: 1 },
    };
    if (method === "Page.createIsolatedWorld") return { executionContextId: 12 };
    if (method === "Runtime.evaluate") return { result: { objectId: "button" } };
    if (method === "DOM.describeNode") return { node: { backendNodeId: 9, localName: "button" } };
    throw new Error(`unexpected method: ${method}`);
  } };
  const helper = new FrameGeometry(frames, [root]);
  const hit = await helper.hit({ x: 300, y: 210 }, root);
  assert.deepEqual(hit.frame_point, { x: 300, y: 210 });
  assert.deepEqual(hitPoints(calls), [["root", 300, 210]]);
  await assert.rejects(helper.hit({ x: 900, y: 210 }, root), { reason: "point_outside_viewport" });
  assert.equal(chrome.tabData.get(2).active, false);
});
