import assert from "node:assert/strict";
import { test } from "node:test";
import { validateNavigationPolicy } from "../navigation-guard.mjs";
import { PopupNavigationRules } from "../popup-navigation-rules.mjs";
import { guardPolicy, setup as setupExtension } from "./harness.mjs";

const start = "https://api.example";
const landing = "https://app.example";
// The click is approved at `start`; `landing` is approved for reading only.
const split = guardPolicy({
  load: { origins: [start, landing], domains: [] }, action: { origins: [start], domains: [] },
});

async function setup() {
  const f = await setupExtension();
  f.agent.popupNavigationRules = new PopupNavigationRules(f.chrome, 0);
  Object.assign(f.chrome.tabData.get(2), { status: "complete", url: `${start}/` });
  return f;
}

// Click, and have the click start one document request per hop.
async function clickThrough(hops, policy = split) {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const send = f.chrome.debugger.sendCommand;
  const answers = [];
  const pause = (target, index) => f.chrome.debugger.onEvent.emit(target, "Fetch.requestPaused", {
    requestId: `hop-${index}`, resourceType: "Document", request: hops[index],
  });
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    if (method === "Input.dispatchMouseEvent" && params.type === "mouseReleased") pause(target, 0);
    if (params?.requestId) {
      answers.push(method);
      if (method === "Fetch.continueRequest" && hops[answers.length]) pause(target, answers.length);
    }
    return send(target, method, params);
  };
  const outcome = await f.run({ ...f.input(epoch), navigation_guard: policy }).then(() => null, error => error);
  return { answers, outcome };
}

const go = "Fetch.continueRequest";
const stop = "Fetch.failRequest";

test("a click's GET lands on a site approved only for reading", async () => {
  for (const method of ["GET", "HEAD"]) {
    const { answers, outcome } = await clickThrough([{ method, url: `${start}/create` }, { method, url: `${landing}/settings` }]);
    assert.deepEqual(answers, [go, go], method);
    assert.equal(outcome, null, `${method}: ${outcome?.reason}`);
  }
});

test("any other or missing method needs the click's own approval at the landing site", async () => {
  for (const method of ["POST", "PUT", "get", "PURGE", undefined]) {
    const { answers, outcome } = await clickThrough([{ method, url: `${landing}/submit` }]);
    assert.deepEqual(answers, [stop], String(method));
    assert.equal(outcome.reason, "navigation_blocked", String(method));
    assert.equal(outcome.detail.origin, landing);
    assert.equal(outcome.detail.approval, "action");
    assert.equal(outcome.detail.input_dispatched, true);
  }
});

test("each redirect hop is checked with the method Chrome reports for it", async () => {
  const submit = { method: "POST", url: `${start}/submit` };
  // A 303 turns the POST into a GET; a 307 repeats it.
  const seeOther = await clickThrough([submit, { method: "GET", url: `${landing}/done` }]);
  assert.deepEqual([seeOther.answers, seeOther.outcome], [[go, go], null]);
  const repeated = await clickThrough([submit, { method: "POST", url: `${landing}/done` }]);
  assert.deepEqual(repeated.answers, [go, stop]);
  assert.equal(repeated.outcome.detail.approval, "action");
});

test("an unapproved site is stopped before its request, naming the approval it lacks", async () => {
  for (const [method, approval] of [["GET", "load"], ["POST", "action"]]) {
    const { answers, outcome } = await clickThrough([{ method, url: "https://denied.example/private" }]);
    assert.deepEqual(answers, [stop]);
    assert.equal(outcome.detail.origin, "https://denied.example");
    assert.equal(outcome.detail.approval, approval);
    assert.ok(!JSON.stringify(outcome.detail).includes("private"));
  }
});

test("a block Chrome reports before the paused request is answered still names the action's approval", async () => {
  const f = await setup();
  const epoch = (await f.fresh()).interaction_epoch;
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    if (method === "Input.dispatchMouseEvent" && params.type === "mouseReleased") {
      f.chrome.debugger.onEvent.emit(target, "Fetch.requestPaused", {
        requestId: "post", resourceType: "Document", request: { method: "POST", url: "https://denied.example/" },
      });
    }
    if (method === "Fetch.failRequest") {
      f.chrome.webNavigation.onErrorOccurred.emit({ tabId: 2, frameId: 0, url: "https://denied.example/", error: "net::ERR_BLOCKED_BY_CLIENT" });
    }
    return send(target, method, params);
  };
  await assert.rejects(f.run({ ...f.input(epoch), navigation_guard: split }), error => error.detail.approval === "action");
});

test("a rule block without a method reports what the policy lacks for that site", async () => {
  for (const [url, policy, reason, approval] of [
    [landing, split, "navigation_blocked", "action"],
    ["https://denied.example", split, "navigation_blocked", "load"],
    [start, split, "granted_navigation_blocked", undefined],
    // The rules cannot express every public name, so the site may be covered.
    ["https://public.com", guardPolicy({
      load: { origins: [start], domains: [], public_sites: true }, action: { origins: [start], domains: [] },
      public_sites: { rules: "com\n", excluded_suffixes: [] },
    }), "granted_navigation_blocked", undefined],
  ]) {
    const f = await setup();
    const epoch = (await f.fresh()).interaction_epoch;
    const send = f.chrome.debugger.sendCommand;
    f.chrome.debugger.sendCommand = (target, method, params) => {
      if (method === "Input.dispatchMouseEvent" && params.type === "mouseReleased") {
        f.chrome.webNavigation.onErrorOccurred.emit({ tabId: 2, frameId: 0, url: `${url}/`, error: "net::ERR_BLOCKED_BY_CLIENT" });
      }
      return send(target, method, params);
    };
    await assert.rejects(f.run({ ...f.input(epoch), navigation_guard: policy }), error => {
      assert.equal(error.reason, reason, url);
      assert.equal(error.detail.approval, approval, url);
      return true;
    });
  }
});

// Chrome's own evaluation order: the highest priority wins, and an allow
// beats a block at the same priority.
function ruleAllows(rules, method, url) {
  const { hostname, href } = new URL(url);
  const inDomains = domains => domains.some(domain => hostname === domain || hostname.endsWith(`.${domain}`));
  const match = rules.filter(({ condition: c }) => (!c.requestMethods || c.requestMethods.includes(method))
    && (!c.excludedRequestMethods || !c.excludedRequestMethods.includes(method))
    && (!c.urlFilter || href.startsWith(c.urlFilter.slice(1)))
    && (!c.regexFilter || new RegExp(c.regexFilter).test(href))
    && (!c.requestDomains || inDomains(c.requestDomains)))
    .sort((a, b) => b.priority - a.priority || (a.action.type === "allow" ? -1 : 1))[0];
  return match?.action.type !== "block";
}

test("popup rules apply the same split by request method", async () => {
  const { chrome } = await setup();
  const scope = await new PopupNavigationRules(chrome).reserve(2, guardPolicy({
    load: { origins: [start, landing], domains: ["read.example", "both.example"], public_sites: true },
    action: { origins: [start], domains: ["both.example"] },
    public_sites: { rules: "com\n", excluded_suffixes: ["excluded.com"] },
  }));
  try {
    await scope.arm();
    const rules = await chrome.declarativeNetRequest.getSessionRules();
    for (const [url, load, act] of [
      [`${start}/`, true, true], [`${landing}/`, true, false],
      ["https://a.read.example/", true, false], ["https://a.both.example/", true, true],
      ["https://public.com/", true, false], ["https://excluded.com/", false, false],
      ["https://denied.example/", false, false],
    ]) {
      assert.equal(ruleAllows(rules, "get", url), load, `GET ${url}`);
      assert.equal(ruleAllows(rules, "head", url), load, `HEAD ${url}`);
      assert.equal(ruleAllows(rules, "post", url), act, `POST ${url}`);
      assert.equal(ruleAllows(rules, "other", url), act, `other ${url}`);
    }
  } finally { await scope.close(); }
});

test("rules for one split are not reused for another", async () => {
  const { chrome } = await setup();
  const rules = new PopupNavigationRules(chrome, 10_000);
  const first = await rules.reserve(2, split);
  await first.arm();
  first.noteInput();
  first.release();
  const second = await rules.reserve(2, guardPolicy({ origins: [start, landing] }), () => first.close());
  assert.notEqual(second, first);
  await second.close();
});

// The fields revision 36 accepted. That extension cannot tell the levels
// apart, so it must refuse the whole plan rather than ignore them.
const REVISION_36_FIELDS = ["origins", "domains", "public_sites", "settle", "fail_closed_on_cancel", "guard_popups"];

test("an extension from before the split refuses the policy, and this one refuses the old shape", async () => {
  assert.doesNotThrow(() => validateNavigationPolicy(split));
  assert.ok(Object.keys(split).some(field => !REVISION_36_FIELDS.includes(field)));
  const { load, action, ...rest } = split;
  for (const policy of [
    { ...rest, ...load }, { ...rest, load }, { ...rest, action }, { ...split, origins: [] },
    { ...split, load: { ...load, hazards: [] } }, { ...split, load: { ...load, public_sites: true } },
    { ...split, load: { ...load, public_sites: { rules: "", excluded_suffixes: [] } } },
  ]) {
    const f = await setup();
    const epoch = (await f.fresh()).interaction_epoch;
    f.chrome.calls.length = 0;
    await assert.rejects(f.run({ ...f.input(epoch), navigation_guard: policy }), { reason: "invalid_plan" });
    assert.ok(!f.chrome.calls.some(([kind]) => kind === "attach" || kind === "cdp"), "refused before attaching");
  }
});
