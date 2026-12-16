import assert from "node:assert/strict";
import { test } from "node:test";
import { createContext, runInContext } from "node:vm";
import { FRAME_RECTS_METHOD } from "../commands.mjs";
import { deferred } from "./fake-chrome.mjs";
import { setup } from "./harness.mjs";

const retryRectangle = [30, 20, 80, 70];
const childUrl = "https://hidden.example/";

async function fixture(slowAttempts, cause) {
  const f = await setup();
  const started = [deferred(), deferred()];
  const released = [deferred(), deferred()];
  const watches = [];
  let captures = 0;
  let now = 0;
  let left = 20;
  const owner = { isConnected: true, localName: "iframe", getClientRects: () => [1],
    getBoundingClientRect: () => ({ left, top: 20, right: left + 50, bottom: 70 }),
    ownerDocument: { defaultView: { visualViewport: { scale: 1, offsetLeft: 0, offsetTop: 0 } } } };
  const renderer = createContext({
    owner,
    document: { getAnimations: () => (cause === "motion" && now > 2000) || (cause === "retry motion" && captures === 2)
      ? [{ playState: "running" }] : [] },
    performance: { now: () => now },
    getComputedStyle: () => new Proxy({ zoom: "1", borderLeftWidth: "0", borderTopWidth: "0", paddingLeft: "0",
      paddingTop: "0", getPropertyValue: () => "" }, { get: (style, key) => style[key] ?? "none" }),
    MutationObserver: class {
      observe() {}
      disconnect() {}
      takeRecords() { return cause === "mutation" && now > 2000 ? [{}] : []; }
    },
    requestAnimationFrame: () => 1, cancelAnimationFrame: () => {}, setTimeout: () => 1, clearTimeout: () => {},
  });
  f.chrome.tabData.get(2).url = "https://example.com/";
  const navigation = f.chrome.webNavigation.getAllFrames;
  f.chrome.webNavigation.getAllFrames = async params => [
    ...(await navigation(params)).map(frame => ({ ...frame, parentFrameId: -1 })),
    { frameId: 12, parentFrameId: 0, url: childUrl },
  ];
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    if (method === "Page.captureScreenshot") {
      const attempt = captures++;
      if (attempt < slowAttempts) {
        started[attempt].resolve();
        await released[attempt].promise;
      }
      return { data: `image ${attempt + 1}` };
    }
    if (method === "Page.getFrameTree") {
      const { frameTree } = await send(target, method, params);
      return { frameTree: { ...frameTree, childFrames: [{ frame: { id: "child", parentId: "root", loaderId: "child-loader", url: childUrl } }] } };
    }
    if (method === "DOM.getFrameOwner") return { backendNodeId: 81 };
    if (method === "DOM.getFlattenedDocument") return { nodes: [{ localName: "iframe", backendNodeId: 81 }] };
    if (method === "DOM.resolveNode") return { object: { objectId: "81" } };
    if (method === "Runtime.callFunctionOn" && params.functionDeclaration.includes("cortexkitScreenshotWatches")) {
      const [token, before] = params.arguments.map(arg => arg.value);
      if (before && captures === 1) left = 30;
      watches.push([token, before]);
      renderer.token = token;
      renderer.before = before;
      const value = runInContext(`(${params.functionDeclaration}).call(owner, token, before)`, renderer);
      return { result: { value: structuredClone(value) } };
    }
    return send(target, method, params);
  };
  const read = { method: "Page.getLayoutMetrics", params: {} };
  const rects = { method: FRAME_RECTS_METHOD, params: { frames: [["root", "loader"], ["child", "child-loader"]], hidden: ["child"] } };
  const capture = { method: "Page.captureScreenshot", params: { format: "png", fromSurface: true, captureBeyondViewport: false, clip: { x: 0, y: 0, width: 100, height: 100, scale: 1 } } };
  const reply = f.run(f.cdp([read, rects, capture, rects, read]));
  const expire = async attempt => {
    await Promise.race([started[attempt].promise, reply.then(() => assert.fail(`capture ${attempt + 1} was never sent`))]);
    now += 2100;
    released[attempt].resolve();
  };
  return { reply, expire, watches, captures: () => captures };
}

test("a slow hidden-tab capture retries with a fresh watch and returns the retry bitmap", async () => {
  const f = await fixture(1);
  await f.expire(0);
  const { results } = await f.reply;
  assert.deepEqual(results[1].result.rects, [retryRectangle]);
  assert.deepEqual(results[2].result, { data: "image 2" });
  assert.deepEqual(results[3].result.rects, [retryRectangle]);
  assert.equal(f.captures(), 2);
  const [[first], , [second]] = f.watches;
  assert.notEqual(first, second);
  assert.deepEqual(f.watches, [[first, true], [first, false], [second, true], [second, false]]);
});

test("two expired screenshot watches black out the retry without a third capture", async () => {
  const f = await fixture(2);
  await f.expire(0);
  await f.expire(1);
  const { results } = await f.reply;
  assert.deepEqual(results[2].result, { data: "image 2" });
  assert.deepEqual(results[3].result.rects, ["full_capture"]);
  assert.equal(f.captures(), 2);
});

test("screenshot retry falls back to full capture if the owner moves during it", async () => {
  const f = await fixture(1, "retry motion");
  await f.expire(0);
  const { results } = await f.reply;
  assert.deepEqual(results[2].result, { data: "image 2" });
  assert.deepEqual(results[3].result.rects, ["full_capture"]);
  assert.equal(f.captures(), 2);
});

for (const cause of ["motion", "mutation"]) {
  test(`expired screenshot watches do not retry after ${cause}`, async () => {
    const f = await fixture(1, cause);
    await f.expire(0);
    const { results } = await f.reply;
    assert.deepEqual(results[3].result.rects, ["full_capture"]);
    assert.equal(f.captures(), 1);
  });
}
