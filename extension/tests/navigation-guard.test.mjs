import assert from "node:assert/strict";
import { test } from "node:test";
import { navigationMatcher, webOrigin } from "../navigation-guard.mjs";
import { route, setup } from "./harness.mjs";
import { deferred } from "./fake-chrome.mjs";

const policy = { origins: ["https://example.com"], domains: [], settle: { ms: 250, quiet_ms: 60 }, fail_closed_on_cancel: true };

test("the grant matcher uses exact origins, HTTPS domain boundaries and listed public names", () => {
  const allows = url => navigationMatcher({
    ...policy,
    origins: ["http://127.0.0.1:8080"],
    domains: ["approved.example"],
    public_sites: { rules: "com\nco.uk\ngithub.io\n*.ck\n!www.ck\n", excluded_suffixes: ["local", "localhost", "corp"] },
  })(webOrigin(url));
  for (const url of ["http://127.0.0.1:8080", "https://sub.approved.example", "http://example.com", "https://a.co.uk", "https://user.github.io", "https://a.b.ck", "https://www.ck"]) {
    assert.equal(allows(url), true, url);
  }
  for (const url of ["https://badapproved.example", "http://sub.approved.example", "https://approved.example:8080", "https://approved.example.evil", "http://localhost", "http://x.local", "http://x.corp", "http://0x7f000001", "http://192.168.1.1", "http://[::1]", "http://2130706433", "http://printer", "https://co.uk", "https://github.io", "https://a.ck", "https://example.com:8080"]) {
    assert.equal(allows(url), false, url);
  }
});

for (const child of [false, true]) {
  test(`blocks an uncovered ${child ? "out-of-process frame" : "main-frame redirect"} during settle and disables interception`, async () => {
    const f = await setup();
    f.chrome.tabData.get(2).status = "complete";
    const epoch = (await f.fresh()).interaction_epoch;
    const plan = { ...f.input(epoch), navigation_guard: policy };
    const order = [];
    const event = f.chrome.debugger.onEvent;
    const root = { tabId: 2 };
    const source = child ? { ...root, sessionId: "child" } : root;
    const pause = (target, requestId, url) => event.emit(target, "Fetch.requestPaused", { requestId, request: { url }, resourceType: "Document" });
    const send = f.chrome.debugger.sendCommand;
    f.chrome.debugger.sendCommand = async (target, method, params) => {
      order.push([target, method, params]);
      if (method === "Fetch.continueRequest" && params.requestId === "first") {
        setTimeout(() => pause(source, "second", "https://denied.example/secret?q=secret"), 5);
      }
      if (method === "Input.dispatchMouseEvent" && params.type === "mouseReleased") {
        pause({ tabId: 1 }, "person", "https://denied.example/");
        pause({ ...root, sessionId: "unrelated" }, "other-target", "https://denied.example/");
        if (child) {
          // A target that isn't waiting may send its first request immediately.
          f.chrome.debugger.attachChild(root, "child", { targetId: "child-frame", type: "iframe" }, () => {
            pause(source, "first", "https://example.com/redirect");
          });
        }
        else pause(source, "first", "https://example.com/redirect");
      }
      if (method === "Runtime.runIfWaitingForDebugger") pause(source, "first", "https://example.com/redirect");
      return send(target, method, params);
    };
    await assert.rejects(f.run(plan), error => error.reason === "navigation_blocked"
      && error.detail.origin === "https://denied.example" && error.detail.input_dispatched === true);
    assert.deepEqual(order.find(([, method]) => method === "Fetch.enable")[2], { patterns: [{ resourceType: "Document", requestStage: "Request" }] });
    assert.deepEqual(order.filter(([, method]) => ["Fetch.continueRequest", "Fetch.failRequest"].includes(method)), [
      [source, "Fetch.continueRequest", { requestId: "first" }],
      [source, "Fetch.failRequest", { requestId: "second", errorReason: "BlockedByClient" }],
    ]);
    assert.ok(order.some(([target, method]) => target.sessionId === source.sessionId && method === "Fetch.disable"));
    const count = order.length;
    pause(root, "after", "https://denied.example/");
    assert.equal(order.length, count);
  });
}

test("cancel fails a document paused in cleanup instead of releasing it to the network", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const pressed = deferred();
  const pendingPress = deferred();
  const send = f.chrome.debugger.sendCommand;
  const detach = f.chrome.debugger.detach;
  const answers = [];
  let paused = false;
  const pause = target => {
    if (paused) return;
    paused = true;
    f.chrome.debugger.onEvent.emit(target, "Fetch.requestPaused", {
      requestId: "cancelled-document", request: { url: "https://denied.example/" }, resourceType: "Document",
    });
    f.chrome.debugger.onEvent.emit(target, "Fetch.requestPaused", {
      requestId: "unchecked-document", request: { url: "https://example.com/" }, resourceType: "Document",
    });
  };
  f.chrome.debugger.sendCommand = (target, method, params) => {
    if (method === "Input.dispatchMouseEvent" && params.type === "mousePressed") {
      pressed.resolve();
      return pendingPress.promise;
    }
    if (method === "Fetch.disable") pause(target);
    if (params?.requestId) answers.push([params.requestId, method]);
    return send(target, method, params);
  };
  f.chrome.debugger.detach = target => {
    pause(target);
    return detach(target);
  };
  const state = await f.agent.prepare(route, { ...f.input(epoch), navigation_guard: policy }, 50);
  const execution = assert.rejects(f.agent.execute(state), error => ["cancelled", "navigation_blocked"].includes(error.reason));
  await pressed.promise;
  await f.agent.cancel(state);
  pendingPress.resolve({});
  await execution;
  assert.deepEqual(answers, [
    ["cancelled-document", "Fetch.failRequest"],
    ["unchecked-document", "Fetch.failRequest"],
  ]);
});

test("Fetch setup failure refuses before input", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = (target, method, params) => method === "Fetch.enable"
    ? Promise.reject(new Error("Fetch unavailable")) : send(target, method, params);
  await assert.rejects(f.run({ ...f.input(epoch), navigation_guard: policy }), { reason: "cdp_error" });
  assert.ok(!f.chrome.calls.some(call => call[2] === "Input.dispatchMouseEvent"));
  assert.equal(f.agent.active.size, 0);
});

test("present has its own fields without displacing a guarded frame-aware CDP plan", async () => {
  const f = await setup();
  f.chrome.allowPopupRecovery = true;
  f.chrome.tabData.get(2).status = "complete";
  const present = { version: 2, action: "present", tab: f.record.handle };
  await assert.rejects(f.run({ ...present, navigation_guard: policy }), { reason: "invalid_plan" });
  assert.ok(!f.chrome.calls.some(([kind]) => kind === "restoreTab"));
  assert.deepEqual(await f.run(present), { tab: present.tab, connection_epoch: 50 });
  const { interaction_epoch } = await f.fresh();
  const plan = {
    ...f.cdp([
      { method: "Page.getFrameTree", params: {} },
      { method: "DOM.enable", params: {} },
      { method: "DOM.focus", params: { backendNodeId: 7 } },
    ]),
    interaction_epoch,
    navigation_guard: policy,
  };
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = (target, method, params) => {
    if (method === "DOM.focus") {
      f.chrome.debugger.onEvent.emit(target, "Fetch.requestPaused", {
        requestId: "focus-nav", request: { url: "https://denied.example/next" }, resourceType: "Document",
      });
    }
    return send(target, method, params);
  };
  await assert.rejects(f.run(plan), error => error.reason === "navigation_blocked"
    && error.detail.origin === "https://denied.example" && error.detail.input_dispatched === true);
  assert.ok(f.chrome.calls.some(call => call[2] === "Fetch.failRequest" && call[3].requestId === "focus-nav"));
  assert.equal(f.chrome.calls.filter(([kind]) => kind === "restoreTab").length, 1);
});
