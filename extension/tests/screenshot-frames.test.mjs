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

function fixture({ complete = true, unknownOwner = false, unverifiable = false, rotated = false, animated = false } = {}) {
  return {
    state: { tabId: 7 },
    sessions: new Map([["oop", { tabId: 7, sessionId: "oop" }]]),
    read: async () => ({ mappings, complete }),
    guard: async () => {},
    async send(target, method, params) {
      switch (method) {
        case "Animation.enable": return {};
        case "Runtime.evaluate": return { result: { value: !animated } };
        case "DOM.enable": return {};
        case "DOM.getFrameOwner": return { backendNodeId: params.frameId === "parent" ? 81 : 82 };
        case "DOM.getFlattenedDocument": return { nodes: [
          { localName: "iframe", backendNodeId: target.sessionId ? 82 : 81 },
          ...(unknownOwner ? [{ localName: "fencedframe", backendNodeId: 83 }] : []),
        ] };
        case "DOM.getBoxModel": return { model: { border: [0, 0, 50, rotated ? 5 : 0, 50, 50, 0, 50] } };
        case "Page.createIsolatedWorld": return { executionContextId: 44 };
        case "DOM.resolveNode": return { object: { objectId: String(params.backendNodeId) } };
        case "Runtime.callFunctionOn": return { result: { value: unverifiable ? null : params.objectId === "81"
          ? [10, 20, 200, 300, 12, 23, rotated] : [1, 2, 45, 50, 1, 2, false] } };
        default: assert.fail(method);
      }
    },
  };
}

test("frame rectangles translate nested layout coordinates across debugger sessions", async () => {
  const { rects } = await screenshotFrameRects(fixture(), expected);
  assert.deepEqual(rects, [[13, 25, 57, 73]]);
});

test("screenshot geometry refuses incomplete, changed, or unverifiable frames", async () => {
  for (const options of [{ complete: false }, { unknownOwner: true }, { unverifiable: true }]) {
    await assert.rejects(screenshotFrameRects(fixture(options), expected), { reason: "screenshot_not_ready" });
  }
  await assert.rejects(screenshotFrameRects(fixture(), { ...expected, frames: [["root", "r"]] }), { reason: "screenshot_not_ready" });
});

test("masked geometry checks for paused activity and masks the full transformed outer owner", async () => {
  await assert.rejects(screenshotFrameRects(fixture({ animated: true }), expected), { reason: "screenshot_not_ready" });
  const { rects } = await screenshotFrameRects(fixture({ rotated: true }), expected);
  assert.deepEqual(rects, [[10, 20, 200, 300]]);
});

test("the screenshot geometry command admits only frame identities", () => {
  assert.equal(classifyCommand({ method: FRAME_RECTS_METHOD, params: expected }), "read");
  assert.throws(() => classifyCommand({ method: FRAME_RECTS_METHOD, params: { ...expected, read: "Page.getFrameTree" } }), { reason: "invalid_command" });
  assert.throws(() => classifyCommand({ method: FRAME_RECTS_METHOD, frame_id: "child", params: expected }), { reason: "invalid_command" });
});
