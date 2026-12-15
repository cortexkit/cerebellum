import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { EventEmitter, once } from "node:events";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { Frames } from "../../../../extension/frames.mjs";
import { screenshotFrameRects } from "../../../../extension/screenshot-frames.mjs";

async function serve(t, host, markup, hostname = host) {
  const server = createServer((_, response) => {
    response.setHeader("Content-Type", "text/html; charset=utf-8");
    response.end(markup);
  });
  server.listen(0, host);
  await once(server, "listening");
  t.after(() => { server.closeAllConnections(); server.close(); });
  return `http://${hostname}:${server.address().port}/`;
}

// Adapt real Chrome DevTools Protocol sessions to the extension's debugger API.
// The webNavigation fixture inventory is separate from Chrome's iframe targets.
function debuggerPipe(browser, input, output, navigation) {
  const pending = new Map();
  const events = new EventEmitter();
  let serial = 0;
  let rootSession;
  let rootTarget;
  let buffer = "";
  output.setEncoding("utf8").on("data", chunk => {
    buffer += chunk;
    let end;
    while ((end = buffer.indexOf("\0")) >= 0) {
      const message = JSON.parse(buffer.slice(0, end));
      buffer = buffer.slice(end + 1);
      if (message.id) {
        const reply = pending.get(message.id);
        pending.delete(message.id);
        if (reply) message.error ? reply.reject(new Error(JSON.stringify(message.error))) : reply.resolve(message.result);
      } else {
        const source = { tabId: 1, sessionId: message.sessionId === rootSession ? undefined : message.sessionId };
        events.emit("cdp", source, message.method, message.params);
      }
    }
  });
  function send(method, params, sessionId) {
    const id = ++serial;
    return new Promise((resolve, reject) => {
      pending.set(id, { resolve, reject });
      input.write(JSON.stringify({ id, method, params, sessionId }) + "\0", error => {
        if (error) { pending.delete(id); reject(error); }
      });
    });
  }
  browser.once("exit", () => {
    for (const reply of pending.values()) reply.reject(new Error("Chrome exited"));
    pending.clear();
  });
  return {
    async attach() {
      const { targetId } = await send("Target.createTarget", { url: "about:blank" });
      rootTarget = targetId;
      ({ sessionId: rootSession } = await send("Target.attachToTarget", { targetId, flatten: true }));
    },
    async selectAnotherTab() {
      const { targetId } = await send("Target.createTarget", { url: "about:blank" });
      await send("Target.activateTarget", { targetId });
    },
    selectFixture: () => send("Target.activateTarget", { targetId: rootTarget }),
    debugger: {
      sendCommand: (target, method, params) => send(method, params, target.sessionId ?? rootSession),
      onEvent: { addListener: fn => events.on("cdp", fn), removeListener: fn => events.off("cdp", fn) },
    },
    webNavigation: { getAllFrames: async () => navigation },
  };
}

// Trace why the watch stopped trusting the iframe bounds, without changing its checks.
function traceWatch(declaration) {
  for (const [source, replacement] of [
    ["function(token, before) {", `function(token, before) {
      const trace = (value, causes, cause) => { if (value) causes.add(cause); return value; };`],
    ["const watch = { token, until: performance.now()", `const openedAt = performance.now();
      const watch = { token, openedAt, until: openedAt`],
    ["const mutations = new MutationObserver(() => { watch.changed = true; });", `
      watch.causes = new Set();
      trace(watch.changed, watch.causes, box ? 'motion' : 'invalid geometry');
      const mutations = new MutationObserver(() => { watch.changed = true; watch.causes.add('mutation'); });`],
    ["!current || !still() || current.some((value, i) => value !== box[i])", `
      trace(!current, watch.causes, 'invalid geometry')
      || trace(!still() || current.some((value, i) => value !== box[i]), watch.causes, 'motion')`],
    ["const changed = watch.changed ||", `const closedAt = performance.now();
      const changed = watch.changed ||`],
    ["watch.hasPendingMutation() || performance.now() >= watch.until || !box || !still()", `
      trace(watch.hasPendingMutation(), watch.causes, 'mutation')
      || trace(performance.now() >= watch.until, watch.causes, 'expiry')
      || trace(!box, watch.causes, 'invalid geometry') || trace(!still(), watch.causes, 'motion')`],
    ["return [box, true];", "return [[box, true], ['watch lost']];"],
    ["return [box, changed];", "return [[box, changed], [...watch.causes], closedAt - watch.openedAt];"],
    ["return [box, watch.changed];", "return [[box, watch.changed], [...watch.causes]];"],
  ]) {
    assert.ok(declaration.includes(source), `cannot trace the geometry watch: ${source}`);
    declaration = declaration.replace(source, replacement);
  }
  return declaration;
}

test("Chrome masks hidden frames in an unselected tab and handles a panned touch viewport", { timeout: 60_000 }, async t => {
  const windows = process.platform === "win32";
  const chromePath = windows ? process.env.CK_IMAGE_TEST_WINDOWS_CHROME : process.env.CK_FRAME_MASK_CFT;
  if (windows || !chromePath) {
    assert.equal(process.env.GITHUB_ACTIONS, "true");
    assert.equal(process.env.RUNNER_ENVIRONMENT, "github-hosted");
  }
  if (windows) assert.ok(chromePath, "the Windows fixture requires installed Chrome Stable");
  const fixture = process.env.CK_FRAME_MASK_FIXTURE;
  assert.ok(fixture);
  const childUrl = await serve(t, windows ? "127.0.0.1" : "127.0.0.2", `<!doctype html><body style="background:lime">
    <span style="display:block;width:2px;height:2px;background:black;animation: pulse 0.4s infinite alternate"></span>
    <style>@keyframes pulse { from {opacity:0} to {opacity:1} }</style></body>`, windows ? "localhost" : "127.0.0.2");
  const rootUrl = await serve(t, "127.0.0.1", `<!doctype html><meta name="viewport" content="width=device-width, initial-scale=1"><body style="background:red"><iframe src="${childUrl}" style="position:absolute;left:20px;top:20px;width:50px;height:50px;border:0"></iframe></body>`);
  const profile = await mkdtemp(join(tmpdir(), "ck-frame-privacy-"));
  const args = ["--headless", "--no-sandbox", "--disable-dev-shm-usage", "--no-first-run",
    "--disable-background-networking", "--no-proxy-server", "--site-per-process", "--remote-debugging-pipe",
    `--user-data-dir=${profile}`, "about:blank"];
  const launcher = fileURLToPath(new URL("./extension-session.py", import.meta.url));
  const browser = windows
    ? spawn("python", [launcher, "--relay-debugger-pipe", chromePath, ...args], { stdio: ["pipe", "pipe", "inherit"] })
    : spawn(chromePath ?? "/opt/google/chrome/chrome", args, { stdio: ["ignore", "ignore", "ignore", "pipe", "pipe"] });
  t.after(async () => {
    if (browser.exitCode === null && browser.signalCode === null && browser.pid) {
      const exited = once(browser, "exit");
      if (windows) browser.stdin.end(); // EOF lets the Python launcher stop Chrome's process tree.
      else browser.kill();
      await exited;
    }
    await rm(profile, { force: true, recursive: true, maxRetries: 15, retryDelay: 100 });
  });
  const chrome = debuggerPipe(browser, browser.stdio[windows ? 0 : 3], browser.stdio[windows ? 1 : 4],
    [{ frameId: 0, parentFrameId: -1, url: rootUrl }, { frameId: 1, parentFrameId: 0, url: childUrl }]);
  const command = chrome.debugger.sendCommand;
  let watchCauses;
  chrome.debugger.sendCommand = async (target, method, params) => {
    if (method !== "Runtime.callFunctionOn" || !params.functionDeclaration.includes("cortexkitScreenshotWatches")) {
      return command(target, method, params);
    }
    const reply = await command(target, method, { ...params, functionDeclaration: traceWatch(params.functionDeclaration) });
    if (Array.isArray(reply.result?.value)) {
      const [geometry, causes, watchedMs] = reply.result.value;
      reply.result.value = geometry;
      watchCauses = causes;
      const [box] = reply.result.value;
      if (!watchCauses.length && (!Array.isArray(box) || box.length !== 7 || !box.slice(0, 6).every(Number.isFinite)
          || typeof box[6] !== "boolean" || !(box[0] < box[2] && box[1] < box[3]))) {
        watchCauses.push("invalid geometry");
      }
      const phase = params.arguments[1].value ? "before" : "after";
      const duration = watchedMs === undefined ? "" : `; watch open to close: ${watchedMs.toFixed(1)} ms`;
      t.diagnostic(`geometry ${phase}: ${JSON.stringify(geometry)}; cause: ${watchCauses.join(", ") || "none"}${duration}`);
    }
    return reply;
  };
  await chrome.attach();
  const state = { tabId: 1 };
  const frames = new Frames(chrome, state, async () => {});
  t.after(() => frames.close());
  const send = (method, params) => chrome.debugger.sendCommand(state, method, params);
  await frames.start();
  await send("Page.navigate", { url: rootUrl });
  let mapping;
  for (let tries = 0; tries < 100; tries++) {
    if ((await send("Runtime.evaluate", { expression: "document.readyState", returnByValue: true })).result.value === "complete") {
      const candidate = await frames.read();
      if (candidate.complete && candidate.mappings.some(frame => frame.parent_id)) { mapping = candidate; break; }
    }
    await sleep(50);
  }
  assert.ok(mapping, "Chrome never exposed the committed iframe");
  const child = mapping.mappings.find(frame => frame.parent_id);
  // The frame mapping keys child sessions by target ID, not CDP session ID.
  const target = frames.sessions.get(child.session_id);
  assert.ok(target?.sessionId, "the fixture must capture an out-of-process iframe");
  const running = await frames.send(target, "Runtime.evaluate", {
    expression: "document.getAnimations().some(animation => animation.playState === 'running')", returnByValue: true,
  });
  assert.equal(running.result.value, true, "the hidden frame must animate");
  await chrome.selectAnotherTab();
  const visibility = () => send("Runtime.evaluate", { expression: "document.visibilityState", returnByValue: true });
  assert.equal((await visibility()).result.value, "hidden", "the screenshot tab must be unselected");
  const expected = { frames: mapping.mappings.map(frame => [frame.frame_id, frame.loader_id]), hidden: [child.frame_id] };
  const capture = async (label, clip) => {
    const start = performance.now();
    try {
      return (await send("Page.captureScreenshot", { format: "png", fromSurface: true, captureBeyondViewport: false, clip })).data;
    } finally {
      t.diagnostic(`${label} Page.captureScreenshot: ${(performance.now() - start).toFixed(1)} ms`);
    }
  };
  const shot = (label, x, y, size) => capture(label, { x, y, width: size, height: size, scale: 1 });
  const bracketCapture = async (label, take, rects) => {
    const before = await screenshotFrameRects(frames, expected);
    assert.deepEqual(before.rects, rects, `${label}: mask before capture`);
    const image = await take();
    assert.deepEqual(await screenshotFrameRects(frames, expected), before, `${label}: mask after capture`);
    return { image, before };
  };
  const hiddenRect = [[20, 20, 70, 70]];
  const { image: whole } = await bracketCapture("hidden whole", () => shot("hidden whole", 0, 0, 100), hiddenRect);
  const { image: region } = await bracketCapture("hidden region", () => shot("hidden region", 45, 45, 50), hiddenRect);
  assert.equal((await visibility()).result.value, "hidden", "capture must not select the tab");
  await chrome.selectFixture();
  assert.equal((await visibility()).result.value, "visible");

  // Hold a watch across two captures with a delay to force expiry. Use the
  // selected tab so background screenshot throttling cannot dominate the delay.
  assert.deepEqual((await screenshotFrameRects(frames, expected)).rects, hiddenRect);
  await shot("expiry control whole", 0, 0, 100);
  await sleep(2_100);
  await shot("expiry control region", 45, 45, 50);
  assert.deepEqual((await screenshotFrameRects(frames, expected)).rects, ["full_capture"]);
  assert.deepEqual(watchCauses, ["expiry"]);
  await send("Emulation.setDeviceMetricsOverride", { width: 800, height: 600, deviceScaleFactor: 1, mobile: true });
  await send("Emulation.setTouchEmulationEnabled", { enabled: true });
  await send("Runtime.evaluate", { expression: "new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))", awaitPromise: true });
  const touch = (type, distance) => send("Input.dispatchTouchEvent", {
    type, touchPoints: type === "touchEnd" ? [] : [{ x: 270 - distance, y: 240, id: 0 }, { x: 270 + distance, y: 240, id: 1 }],
  });
  await touch("touchStart", 40);
  for (const distance of [50, 60, 75, 90, 110]) {
    await touch("touchMove", distance);
    await sleep(30);
  }
  await touch("touchEnd");
  let pannedViewport;
  for (let tries = 0; tries < 20; tries++) {
    ({ cssVisualViewport: pannedViewport } = await send("Page.getLayoutMetrics", {}));
    if (pannedViewport.offsetX > 1 && pannedViewport.offsetY > 1) break;
    await sleep(50);
  }
  assert.ok(pannedViewport.scale > 1, JSON.stringify(pannedViewport));
  assert.ok(pannedViewport.offsetX > 1 && pannedViewport.offsetY > 1, JSON.stringify(pannedViewport));
  const { image: panned, before: pannedBefore } = await bracketCapture("panned viewport", () => capture("panned viewport", {
    x: pannedViewport.pageX, y: pannedViewport.pageY,
    width: pannedViewport.clientWidth, height: pannedViewport.clientHeight, scale: 1,
  }), ["full_capture"]);
  await send("Emulation.setPageScaleFactor", { pageScaleFactor: 1 });
  await send("Emulation.setTouchEmulationEnabled", { enabled: false });
  await send("Emulation.clearDeviceMetricsOverride", {});
  await send("Runtime.evaluate", { expression: "document.querySelector('iframe').style.transform='translateX(15px)'" });
  assert.deepEqual((await screenshotFrameRects(frames, expected)).rects, [[35, 20, 85, 70]]);
  await screenshotFrameRects(frames, expected);

  await send("Runtime.evaluate", { expression: "{ const animation = document.querySelector('iframe').animate([{opacity:1},{opacity:0}], 30000); animation.pause(); globalThis.fixtureAnimation = animation; }" });
  assert.deepEqual((await screenshotFrameRects(frames, expected)).rects, ["full_capture"]);
  await screenshotFrameRects(frames, expected);
  await send("Runtime.evaluate", { expression: `{
    globalThis.fixtureAnimation.cancel();
    const sheet = new CSSStyleSheet();
    sheet.replaceSync('iframe { left: 20px !important; }');
    document.adoptedStyleSheets = [sheet];
    const rule = sheet.cssRules[0];
    let right = false;
    function move() {
      right = !right;
      rule.style.setProperty('left', right ? '20px' : '90px', 'important');
      requestAnimationFrame(move);
    }
    requestAnimationFrame(move);
  }` });
  await screenshotFrameRects(frames, expected);
  // Give the selected test tab enough frames for the oscillation to occur.
  // The screenshot adapter itself never waits for animation-frame callbacks.
  await send("Runtime.evaluate", { expression: "new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))", awaitPromise: true });
  await shot("moving iframe", 0, 0, 150);
  assert.deepEqual((await screenshotFrameRects(frames, expected)).rects, ["full_capture"]);
  await writeFile(fixture, JSON.stringify({ whole, region, panned, pannedViewport, pannedRects: pannedBefore.rects }));
});
