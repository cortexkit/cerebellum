import assert from "node:assert/strict";
import { test } from "node:test";
import { release, setup, turn } from "./harness.mjs";
import { BrowserEvents } from "../events.mjs";

// The adapter shows the page after an unconfirmed click only if the next
// document read reports the interaction epoch of the snapshot the click was
// chosen on. These tests click on page A, let the tab navigate, and compare
// that epoch.
const metadata = { method: "Page.getFrameTree", params: {} };
const B = "https://example.com/b";
const C = "https://example.com/c";
const byClick = { transitionType: "link", transitionQualifiers: [] };
const byScript = { transitionType: "link", transitionQualifiers: ["client_redirect"] };

// `after` runs once the click's release has reached Chrome, before the plan ends.
async function clickThenRead(after) {
  const f = await setup();
  new BrowserEvents(f.chrome, f.tabs, f.epochs, f.agent).listen();
  let clock = Date.now();
  const page = {
    advance: ms => { clock += ms; },
    start(url) {
      f.chrome.webNavigation.onBeforeNavigate.emit({ tabId: 2, frameId: 0, url, timeStamp: clock });
    },
    async commit(url, transition) {
      const documentId = `document ${url}`;
      Object.assign(f.chrome.tabData.get(2), { url, documentId });
      f.chrome.observations.delete("2:0");
      f.chrome.sentinels.delete("2:0");
      f.chrome.webNavigation.onCommitted.emit({ tabId: 2, frameId: 0, url, documentId, timeStamp: clock, ...transition });
      for (let i = 0; i < 5; i++) await turn();
    },
    async open(url, transition) { page.start(url); await page.commit(url, transition); },
    // Chrome names the sending document; the fake observer does not.
    async input(url, type) {
      const interactions = [{ sequence: 1, at: 1, kind: type }];
      f.chrome.runtime.onMessage.emit({ kind: "agent-interaction", documentId: `observer ${url}`, sequence: 1, enabled: true, age: 1, observedAt: 1, interactions },
        { id: f.chrome.runtime.id, tab: { id: 2 }, frameId: 0, documentId: `document ${url}` });
      for (let i = 0; i < 5; i++) await turn();
    },
  };
  const before = (await f.fresh()).interaction_epoch;
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    const result = await send(target, method, params);
    if (method === release.method && params.type === release.params.type) await after(page, f);
    return result;
  };
  await assert.rejects(f.run(f.input(before)), { reason: "observer_unavailable" });
  const next = await f.run(f.cdp([metadata]));
  assert.equal(next.observer_available, true);
  return { counted: next.interaction_epoch - before, cause: next.interaction_cause };
}

test("a click's landing and its redirects are not the person's navigation", async () => {
  for (const [name, after] of Object.entries({
    landing: page => page.open(B, byClick),
    "form landing": page => page.open(B, { transitionType: "form_submit", transitionQualifiers: [] }),
    "one server redirect": page => {
      page.start(B);
      return page.commit(C, { transitionType: "link", transitionQualifiers: ["server_redirect"] });
    },
    "one client redirect": async page => {
      await page.open(B, byClick);
      await page.open(C, byScript);
    },
    "one client redirect after a while on a watched page": async page => {
      await page.open(B, byClick);
      page.advance(3000);
      await page.open(C, byScript);
    },
    "one client redirect before the observer was installed": async (page, f) => {
      const inject = f.chrome.scripting.executeScript;
      f.chrome.scripting.executeScript = () => new Promise(() => {});
      await page.open(B, byClick);
      page.advance(40);
      page.start(C);
      f.chrome.scripting.executeScript = inject;
      await page.commit(C, byScript);
    },
  })) {
    assert.deepEqual(await clickThenRead(after), { counted: 0, cause: undefined }, name);
  }
});

test("a page the person opened from the browser after the click's landing counts", async () => {
  for (const transition of [
    { transitionType: "typed", transitionQualifiers: ["from_address_bar"] },
    { transitionType: "link", transitionQualifiers: ["from_address_bar"] },
    { transitionType: "link", transitionQualifiers: ["forward_back"] },
    { transitionType: "auto_bookmark", transitionQualifiers: [] },
    { transitionType: "reload", transitionQualifiers: [] },
    // A redirect qualifier does not outweigh the browser's own report.
    { transitionType: "reload", transitionQualifiers: ["client_redirect"] },
    { transitionType: "link", transitionQualifiers: ["client_redirect", "forward_back"] },
  ]) {
    assert.deepEqual(await clickThenRead(async page => {
      await page.open(B, byClick);
      await page.open(C, transition);
    }), { counted: 1, cause: "navigation.main" }, JSON.stringify(transition));
  }
});

test("a page the person opened before the click loaded anything is not taken for its landing", async () => {
  assert.deepEqual(await clickThenRead(page => page.open(C, { transitionType: "typed", transitionQualifiers: ["from_address_bar"] })),
    { counted: 1, cause: "navigation.main" });
});

test("a page the person opened by clicking on the landing page counts", async () => {
  // A link: Chrome reports nothing that marks it as the page's own redirect.
  assert.ok((await clickThenRead(async page => {
    await page.open(B, byClick);
    await page.open(C, byClick);
  })).counted > 0);
  // A script the person's click runs navigates exactly like a page's own
  // redirect. Only the input on the landing page tells them apart, whether
  // its message arrives before or after that page is gone.
  for (const late of [false, true]) {
    const { counted, cause } = await clickThenRead(async page => {
      await page.open(B, byClick);
      if (!late) await page.input(B, "pointerdown");
      await page.open(C, byScript);
      if (late) await page.input(B, "pointerdown");
    });
    assert.deepEqual([counted, cause], [1, "input.pointerdown.main"], String(late));
  }
});

test("Back or the address bar counts even if the site only swaps its view", async () => {
  for (const event of ["onHistoryStateUpdated", "onReferenceFragmentUpdated"]) {
    const afterChange = (transitionQualifiers, frameId = 0) => clickThenRead(async (page, f) => {
      await page.open(B, byClick);
      f.chrome.webNavigation[event].emit({ tabId: 2, frameId, url: `${B}#view`, documentId: `document ${B}`,
        timeStamp: Date.now(), transitionType: "link", transitionQualifiers });
    });
    for (const qualifiers of [["forward_back"], ["from_address_bar"], ["client_redirect", "forward_back"]]) {
      assert.deepEqual(await afterChange(qualifiers), { counted: 1, cause: "navigation.main" }, `${event} ${qualifiers}`);
    }
    // The page's own pushState, a link to an anchor, and a child frame's history.
    for (const [qualifiers, frameId] of [[[], 0], [["client_redirect"], 0], [["forward_back"], 7]]) {
      assert.deepEqual(await afterChange(qualifiers, frameId), { counted: 0, cause: undefined }, `${event} ${qualifiers} ${frameId}`);
    }
  }
});

test("a script navigation counts if nothing watched the landing page for a while", async () => {
  assert.deepEqual(await clickThenRead(async (page, f) => {
    const inject = f.chrome.scripting.executeScript;
    f.chrome.scripting.executeScript = async () => { throw new Error("Cannot access contents of the page."); };
    await page.open(B, byClick);
    f.chrome.scripting.executeScript = inject;
    page.advance(3000);
    await page.open(C, byScript);
  }), { counted: 1, cause: "navigation.main" });
});
