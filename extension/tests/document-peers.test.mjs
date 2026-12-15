import assert from "node:assert/strict";
import { test } from "node:test";
import { fakeChrome, deferred } from "./fake-chrome.mjs";
import { start } from "../service-worker.mjs";
import { Frames } from "../frames.mjs";

const PUBLIC = "8.8.8.8";
const PRIVATE = "127.0.0.1";
const URL = "https://example.com/page";

async function fixture() {
  const chrome = fakeChrome();
  const { tabs, peers } = start(chrome);
  await tabs.join(1, "handed");
  const { webNavigation: nav, webRequest: req } = chrome;
  let timeStamp = 0;
  const emit = (event, details = {}) => event.emit({ tabId: 1, frameId: 0, url: URL,
    timeStamp: ++timeStamp, requestId: "request", ...details });
  const flush = () => new Promise(resolve => setImmediate(resolve));
  const complete = (ip = PUBLIC, extras = {}) => {
    emit(nav.onBeforeNavigate, extras);
    emit(req.onBeforeRequest, extras);
    emit(req.onResponseStarted, { ...extras, ip });
    emit(nav.onCommitted, { documentId: "main", ...extras });
  };
  // The actual bridge frame collector consumes the service worker's store.
  const mappings = async ({ tabId = 1, main = "main", child } = {}) => {
    await flush();
    chrome.tabData.get(tabId).url = URL;
    chrome.tabData.get(tabId).documentId = main;
    const navigation = chrome.webNavigation.getAllFrames;
    const send = chrome.debugger.sendCommand;
    chrome.webNavigation.getAllFrames = async args => [
      ...(await navigation(args)).map(frame => ({ ...frame, parentFrameId: -1 })),
      ...(child ? [{ frameId: 9, parentFrameId: 0, url: URL, documentId: child }] : []),
    ];
    chrome.debugger.sendCommand = async (...args) => {
      const { frameTree } = await send(...args);
      if (child) frameTree.childFrames = [{ frame: { id: "child", parentId: "root", loaderId: "child-loader", url: URL } }];
      return { frameTree };
    };
    const frames = new Frames(chrome, { tabId }, async () => {}, peers);
    try { return (await frames.read()).mappings.map(frame => frame.remote_ip_address); }
    finally {
      frames.close();
      chrome.webNavigation.getAllFrames = navigation;
      chrome.debugger.sendCommand = send;
    }
  };
  return { tabs, chrome, nav, req, emit, complete, mappings, flush };
}

test("only the committed main and child documents receive their own peer, through redirects", async () => {
  const f = await fixture();
  const initial = { url: "https://example.net/go" };
  f.emit(f.nav.onBeforeNavigate, initial);
  f.emit(f.req.onBeforeRequest, initial);
  f.emit(f.req.onBeforeRequest);
  f.emit(f.req.onResponseStarted, { ip: PUBLIC });
  f.emit(f.nav.onCommitted, { documentId: "main" });
  f.complete(PRIVATE, { frameId: 9, parentDocumentId: "main", documentId: "child" });
  assert.deepEqual(await f.mappings({ child: "child" }), [PUBLIC, PRIVATE]);
  assert.deepEqual(await f.mappings({ main: "same-url-new-doc", child: "unknown-child" }), [undefined, undefined]);
});

test("cached, missing-IP, conflicting and late responses cannot prove a document peer", async () => {
  for (const kind of ["cache", "no IP", "late", "competing", "replacement"]) {
    const f = await fixture();
    f.complete();
    assert.deepEqual(await f.mappings(), [PUBLIC]);
    f.emit(f.nav.onBeforeNavigate);
    f.emit(f.req.onBeforeRequest);
    if (kind === "replacement") f.emit(f.nav.onBeforeNavigate);
    if (kind === "competing" || kind === "replacement") f.emit(f.req.onBeforeRequest, { requestId: "other" });
    const response = { ip: kind === "no IP" ? undefined : PUBLIC, fromCache: kind === "cache" };
    if (kind !== "late") f.emit(f.req.onResponseStarted, response);
    f.emit(f.nav.onCommitted, { documentId: "next" });
    f.emit(f.req.onCompleted, response);
    assert.deepEqual(await f.mappings({ main: "next" }), [undefined], kind);
  }
});

test("outside tabs and a membership withdrawal racing response delivery cannot leave peer facts", async () => {
  const f = await fixture();
  f.complete(PUBLIC, { tabId: 2 });
  assert.deepEqual(await f.mappings({ tabId: 2 }), [undefined]);
  f.complete();
  assert.deepEqual(await f.mappings(), [PUBLIC]);

  const wait = deferred();
  const eligible = f.tabs.eligible.bind(f.tabs);
  f.tabs.eligible = async tabId => { await wait.promise; return eligible(tabId); };
  f.complete(PRIVATE, { documentId: "next" });
  await f.flush();
  await f.tabs.toggle(1);
  wait.resolve();
  await f.tabs.join(1, "handed");
  assert.deepEqual(await f.mappings(), [undefined]);
  assert.deepEqual(await f.mappings({ main: "next" }), [undefined]);
});
