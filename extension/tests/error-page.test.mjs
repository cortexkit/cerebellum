import assert from "node:assert/strict";
import { test } from "node:test";
import { BrowserEvents } from "../events.mjs";
import { PopupNavigationRules } from "../popup-navigation-rules.mjs";
import { guardPolicy, read, setup as setupExtension, turn } from "./harness.mjs";

const blocked = "https://blocked.example/settings";
const metadata = [{ method: "Page.getNavigationHistory", params: {} }, { method: "Page.getFrameTree", params: {} }];
const navigate = { method: "Page.navigate", params: { url: blocked } };

async function setup() {
  const f = await setupExtension();
  f.agent.popupNavigationRules = new PopupNavigationRules(f.chrome, 0);
  new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent).listen();
  Object.assign(f.chrome.tabData.get(2), { status: "complete", url: "https://example.com/", documentId: "document-2" });
  await f.fresh();
  let failed = null;
  // Chrome puts its error page where the page would be. The debugger reports
  // the failed address as unreachableUrl, while no observer can be injected.
  const showErrorPage = (error, { listed = true, url = blocked } = {}) => {
    failed = { listed };
    f.chrome.tabData.get(2).documentId = "error-document";
    f.chrome.observations.delete("2:0");
    f.chrome.sentinels.delete("2:0");
    f.chrome.webNavigation.onErrorOccurred.emit({ tabId: 2, frameId: 0, url, error });
  };
  const showPage = url => {
    failed = null;
    Object.assign(f.chrome.tabData.get(2), { url, documentId: "landed-document" });
    f.chrome.webNavigation.onBeforeNavigate.emit({ tabId: 2, frameId: 0, url });
    f.chrome.webNavigation.onCommitted.emit({ tabId: 2, frameId: 0, documentId: "landed-document" });
  };
  const { executeScript } = f.chrome.scripting;
  f.chrome.scripting.executeScript = async options => {
    if (failed) throw new Error("Frame with ID 0 is showing error page");
    return executeScript(options);
  };
  const { getAllFrames } = f.chrome.webNavigation;
  f.chrome.webNavigation.getAllFrames = async query => {
    const frames = await getAllFrames(query);
    // Chrome versions differ in which address they list for an error page.
    if (failed) Object.assign(frames[0], { errorOccurred: true, url: failed.listed ? blocked : "chrome-error://chromewebdata/" });
    return frames;
  };
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    const result = await send(target, method, params);
    if (method === "Page.getFrameTree" && failed) {
      Object.assign(result.frameTree.frame, { url: "chrome-error://chromewebdata/", unreachableUrl: blocked });
    }
    if (method === "Page.navigate") showPage(params.url);
    return result;
  };
  // Our rules are active for `tabId` when Chrome reports the block.
  const block = async ({ tabId = 2, prepare = () => {}, url, ...policy } = {}) => {
    const rules = await f.agent.popupNavigationRules.reserve(tabId, guardPolicy(policy));
    prepare();
    showErrorPage("net::ERR_BLOCKED_BY_CLIENT", { url });
    await rules.close();
  };
  const policy = guardPolicy({ origins: ["https://blocked.example"], settle: { ms: 250, quiet_ms: 60 } });
  const leave = () => f.run({ ...f.cdp([navigate]), navigation_guard: policy });
  return { ...f, showErrorPage, showPage, block, leave };
}

test("a tab leaves the error page of a blocked navigation once the site is approved", async () => {
  for (const listed of [true, false]) {
    const f = await setup();
    f.showErrorPage("net::ERR_BLOCKED_BY_CLIENT", { listed });
    const stuck = await f.run(f.cdp([read]));
    assert.equal(stuck.observer_available, false, "nothing can observe an error page");
    await f.leave();
    await turn();
    const landed = await f.run(f.cdp(metadata));
    assert.equal(landed.observer_available, true);
    assert.equal(landed.error_page, undefined);
    assert.equal((await f.fresh()).observer_available, true);
  }
});

test("reloading from Chrome also recovers the tab", async () => {
  const f = await setup();
  await f.block();
  await f.run(f.cdp([read]));
  f.showPage(blocked);
  await turn();
  const landed = await f.fresh();
  assert.equal(landed.observer_available, true);
  assert.equal((await f.run(f.cdp(metadata))).error_page, undefined);
});

test("a page read says whether the error page came from a block", async () => {
  const f = await setup();
  await f.block();
  assert.equal((await f.run(f.cdp(metadata))).error_page, "blocked");
  // Stopping a new attempt leaves the same error page in place.
  f.chrome.webNavigation.onErrorOccurred.emit({ tabId: 2, frameId: 0, url: blocked, error: "net::ERR_ABORTED" });
  assert.equal((await f.run(f.cdp(metadata))).error_page, "blocked");
  f.showErrorPage("net::ERR_NAME_NOT_RESOLVED");
  assert.equal((await f.run(f.cdp(metadata))).error_page, "not_loaded");
  // Without our rules in place, something else blocked the person's page.
  f.showErrorPage("net::ERR_BLOCKED_BY_CLIENT");
  assert.equal((await f.run(f.cdp(metadata))).error_page, "not_loaded");
});

test("a block stays named when Chrome reports it after our rules are gone", async () => {
  const f = await setup();
  const seen = await f.fresh();
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    if (method === "Page.navigate") {
      f.chrome.debugger.onEvent.emit(target, "Fetch.requestPaused", {
        requestId: "hop", resourceType: "Document", request: { method: "GET", url: blocked },
      });
      return {};
    }
    return send(target, method, params);
  };
  await assert.rejects(f.run({
    ...f.cdp([navigate]), interaction_epoch: seen.interaction_epoch, observer_continuity: seen.observer_continuity,
    navigation_guard: guardPolicy({ settle: { ms: 250, quiet_ms: 60 } }),
  }), { reason: "navigation_blocked" });
  assert.equal(f.agent.popupNavigationRules.active, null);
  f.chrome.debugger.sendCommand = send;
  f.showErrorPage("net::ERR_BLOCKED_BY_CLIENT");
  assert.equal((await f.run(f.cdp(metadata))).error_page, "blocked");
  // A later failure of the same address has its own cause.
  f.showErrorPage("net::ERR_NAME_NOT_RESOLVED");
  assert.equal((await f.run(f.cdp(metadata))).error_page, "not_loaded");
  f.showErrorPage("net::ERR_BLOCKED_BY_CLIENT");
  assert.equal((await f.run(f.cdp(metadata))).error_page, "not_loaded");
});

test("a site the person's own blocker stopped is not named as our block", async () => {
  const f = await setup();
  const cause = async () => (await f.run(f.cdp(metadata))).error_page;
  // Our rules belong to another tab.
  await f.block({ tabId: 1 });
  assert.equal(await cause(), "not_loaded");
  // They belong to this tab, but allow the site.
  await f.block({ origins: ["https://blocked.example"] });
  assert.equal(await cause(), "not_loaded");
  // This tab is a popup of theirs, opened after the plan ended.
  await f.block({ tabId: 1, prepare: () => {
    f.tabs.tabs.set(1, f.record);
    f.chrome.webNavigation.onCreatedNavigationTarget.emit({ sourceTabId: 1, tabId: 2 });
    f.tabs.tabs.delete(1);
  } });
  assert.equal(await cause(), "blocked");
});

test("a public site the person's own blocker stopped is not named as our block", async () => {
  const f = await setup();
  const public_sites = { rules: "example\n", excluded_suffixes: ["excluded.example"] };
  const named = { origins: ["https://example.com"], domains: [] };
  const everyPublicSite = { ...named, public_sites: true };
  const cause = async (options, url) => {
    await f.block({ public_sites, url, ...options });
    return (await f.run(f.cdp(metadata))).error_page;
  };
  assert.equal(await cause({}), "not_loaded");
  // Chrome doesn't say how the request was sent, and our rules stop some.
  for (const levels of [{ load: named, action: everyPublicSite }, { load: everyPublicSite, action: named }]) {
    assert.equal(await cause(levels), "blocked");
  }
  // Our rules stop these even with an approval for all public sites.
  for (const url of ["https://example/", "https://blocked.example:8443/", "https://site.excluded.example/", `https://${"a".repeat(32)}.example/`]) {
    assert.equal(await cause({}, url), "blocked", url);
  }
  // An approval that names the long address does reach Chrome's rules.
  const long = `https://${"a".repeat(32)}.example`;
  assert.equal(await cause({ origins: [long] }, `${long}/`), "not_loaded");
});

test("a page the person loaded while navigation waited for the rules is not replaced", async () => {
  const sent = f => f.chrome.calls.some(call => call[2] === "Page.navigate");
  // Another action still holds the rules when the person reloads the page.
  let f = await setup();
  f.showErrorPage("net::ERR_BLOCKED_BY_CLIENT");
  const held = await f.agent.popupNavigationRules.reserve(1, guardPolicy());
  let leaving = f.leave();
  for (let i = 0; i < 20; i++) await turn();
  f.showPage(blocked);
  await held.close();
  await assert.rejects(leaving, { reason: "observer_unavailable" });
  assert.equal(sent(f), false);

  // The reload finishes during the last group check before sending.
  f = await setup();
  f.showErrorPage("net::ERR_BLOCKED_BY_CLIENT");
  const { query } = f.chrome.tabs;
  f.chrome.tabs.query = async options => {
    const members = await query(options);
    if (options.groupId !== undefined && f.agent.popupNavigationRules.active?.groupMembers) f.showPage(blocked);
    return members;
  };
  leaving = f.leave();
  await assert.rejects(leaving, { reason: "observer_unavailable" });
  assert.equal(sent(f), false);
});

test("only an error page is exempt: an unobserved website still refuses navigation", async () => {
  const f = await setup();
  await assert.rejects(f.leave(), { reason: "observer_unavailable" });
  assert.ok(!f.chrome.calls.some(call => call[2] === "Page.navigate"));
});

test("a child frame showing an error page does not make the rest of the tab unreadable", async () => {
  const f = await setup();
  const { getAllFrames } = f.chrome.webNavigation;
  let child = { frameId: 5, parentFrameId: 0, url: "https://widget.example/", documentId: "child-error", errorOccurred: true };
  f.chrome.webNavigation.getAllFrames = async query => [...await getAllFrames(query), child];
  const { executeScript } = f.chrome.scripting;
  let childError = "Frame with ID 5 is showing error page";
  f.chrome.scripting.executeScript = async options => {
    if (options.target.documentIds?.[0] === child.documentId) throw new Error(childError);
    return executeScript(options);
  };
  const seen = await f.fresh();
  assert.equal(seen.observer_available, true);
  await f.run(f.input(seen.interaction_epoch));
  // An aborted navigation sets the same flag but keeps a live document,
  // where the person can still type unobserved.
  child = { ...child, documentId: "child-live" };
  childError = "Cannot access contents of the page. Extension manifest must request permission to access the respective host.";
  assert.equal((await f.run(f.cdp([read]))).observer_available, false);
});
