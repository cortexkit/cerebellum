import assert from "node:assert/strict";
import { test } from "node:test";
import { classifyCommand, FRAME_RECTS_METHOD } from "../commands.mjs";
import { screenshotFrameRects } from "../screenshot-frames.mjs";

const mappings = [
  { frame_id: "root", loader_id: "r", session_id: "root" },
  { frame_id: "parent", parent_id: "root", loader_id: "p", session_id: "oop" },
  { frame_id: "child", parent_id: "parent", loader_id: "c", session_id: "oop" },
];
const expected = { frames: mappings.map(frame => [frame.frame_id, frame.loader_id]), hidden: ["child"] };

function fixture({ complete = true, unknownOwner = false, unverifiable = false, rotated = false, animatedOwner, animatedChild = false } = {}) {
  return {
    state: { tabId: 7 },
    sessions: new Map([["oop", { tabId: 7, sessionId: "oop" }]]),
    read: async () => ({ mappings, complete }),
    guard: async () => {},
    async send(target, method, params) {
      switch (method) {
        case "DOM.enable": return {};
        case "DOM.getFrameOwner": return { backendNodeId: params.frameId === "parent" ? 81 : 82 };
        case "DOM.getFlattenedDocument": return { nodes: [
          { localName: "iframe", backendNodeId: target.sessionId ? 82 : 81 },
          ...(unknownOwner ? [{ localName: "fencedframe", backendNodeId: 83 }] : []),
        ] };
        case "Page.getLayoutMetrics": return { cssVisualViewport: { clientWidth: 800, clientHeight: 600 } };
        case "Page.createIsolatedWorld": {
          if (animatedChild) assert.notEqual(params.frameId, "child", "animation inside the hidden document is irrelevant");
          return { executionContextId: 44 };
        }
        case "DOM.resolveNode": return { object: { objectId: String(params.backendNodeId) } };
        case "Runtime.callFunctionOn": {
          assert.notEqual(params.awaitPromise, true, "background masks must not await animation callbacks");
          if (unverifiable) return { exceptionDetails: {} };
          const rect = params.objectId === "81" ? [10, 20, 200, 300, 12, 23, rotated] : [1, 2, 45, 50, 1, 2, false];
          return { result: { value: [rect, animatedOwner === params.objectId] } };
        }
        default: assert.fail(method);
      }
    },
  };
}

test("frame rectangles translate nested layout coordinates across debugger sessions", async () => {
  const { rects } = await screenshotFrameRects(fixture(), expected);
  assert.deepEqual(rects, [[13, 25, 57, 73]]);
});

test("animation inside the hidden document does not prevent masking its owner", async () => {
  const { rects } = await screenshotFrameRects(fixture({ animatedChild: true }), expected);
  assert.deepEqual(rects, [[13, 25, 57, 73]]);
});

test("screenshot geometry refuses incomplete, changed, or unverifiable frames", async () => {
  for (const options of [{ complete: false }, { unknownOwner: true }, { unverifiable: true }]) {
    await assert.rejects(screenshotFrameRects(fixture(options), expected), { reason: "screenshot_not_ready" });
  }
  await assert.rejects(screenshotFrameRects(fixture(), { ...expected, frames: [["root", "r"]] }), { reason: "screenshot_not_ready" });
});

test("moving owners use the enclosing frame or viewport instead of refusing", async () => {
  assert.deepEqual((await screenshotFrameRects(fixture({ animatedOwner: "81" }), expected)).rects, [[0, 0, 800, 600]]);
  assert.deepEqual((await screenshotFrameRects(fixture({ animatedOwner: "82" }), expected)).rects, [[10, 20, 200, 300]]);
});

test("a transformed containing iframe is painted in full", async () => {
  const { rects } = await screenshotFrameRects(fixture({ rotated: true }), expected);
  assert.deepEqual(rects, [[10, 20, 200, 300]]);
});

test("the screenshot geometry command admits only frame identities", () => {
  assert.equal(classifyCommand({ method: FRAME_RECTS_METHOD, params: expected }), "read");
  assert.throws(() => classifyCommand({ method: FRAME_RECTS_METHOD, params: { ...expected, read: "Page.getFrameTree" } }), { reason: "invalid_command" });
  assert.throws(() => classifyCommand({ method: FRAME_RECTS_METHOD, frame_id: "child", params: expected }), { reason: "invalid_command" });
});
