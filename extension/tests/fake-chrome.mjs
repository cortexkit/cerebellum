import { sentinel } from "./sentinel-fixture.mjs";

export class Event {
  listeners = new Set();
  addListener = fn => this.listeners.add(fn);
  removeListener = fn => this.listeners.delete(fn);
  emit(...args) { for (const fn of this.listeners) fn(...args); }
}

export function deferred() {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

export function fakeChrome({ documentAgeMs } = {}) {
  const calls = [];
  const tabData = new Map([[1, { id: 1, windowId: 3, groupId: -1, active: true }], [2, { id: 2, windowId: 3, groupId: -1, active: false }]]);
  const groups = new Map();
  const store = {};
  const localStore = {};
  const observations = new Map();
  const sentinels = new Map();
  const autoAttach = new Map();
  const sessionRules = new Map();
  const targetKey = target => JSON.stringify([target.tabId, target.sessionId]);
  let nextDocument = 0;
  let nextTab = 10;
  // Chrome gives every new group a fresh id; the first one here is 7.
  let nextGroup = 7;
  const ports = [];
  const chrome = {
    calls, tabData, groups, observations, ports, sentinels,
    now: () => performance.timeOrigin + performance.now(),
    input(tabId, event, frameId = 0) { return sentinels.get(`${tabId}:${frameId}`)?.event({ isTrusted: true, ...event }); },
    inputFromCommand(tabId, params, event, frameId = 0) {
      const observer = sentinels.get(`${tabId}:${frameId}`);
      return observer?.event({ isTrusted: true, timeStamp: observer.eventTimestamp(params.timestamp), ...event });
    },
    runtime: {
      id: "test-extension", onMessage: new Event(), onStartup: new Event(), onInstalled: new Event(),
      connectNative(name) {
        calls.push(["connectNative", name]);
        const port = { onMessage: new Event(), onDisconnect: new Event(), onPost: new Event(), sent: [], postMessage(frame) { this.sent.push(structuredClone(frame)); this.onPost.emit(frame); }, disconnect() { this.onDisconnect.emit(); } };
        ports.push(port);
        return port;
      },
    },
    storage: {
      session: { async get(key) { return { [key]: store[key] }; }, async set(value) { Object.assign(store, value); } },
      local: {
        async get(key) { return { [key]: structuredClone(localStore[key]) }; },
        async set(value) { Object.assign(localStore, structuredClone(value)); },
        async remove(key) { delete localStore[key]; },
      },
    },
    localStore,
    // Chrome clears storage.session when the extension is reloaded, updated or
    // disabled, and when the browser restarts; storage.local stays.
    clearSession() { for (const key of Object.keys(store)) delete store[key]; },
    permissions: { async contains(options) { calls.push(["hostPermission", options]); return true; } },
    declarativeNetRequest: {
      MAX_NUMBER_OF_REGEX_RULES: 1000,
      async isRegexSupported({ regex }) { new RegExp(regex); return { isSupported: true }; },
      MAX_NUMBER_OF_SESSION_RULES: 5000,
      async getSessionRules() { return structuredClone([...sessionRules.values()]); },
      async updateSessionRules({ removeRuleIds = [], addRules = [] }) {
        calls.push(["sessionRules", removeRuleIds, addRules]);
        for (const id of removeRuleIds) sessionRules.delete(id);
        for (const rule of addRules) sessionRules.set(rule.id, structuredClone(rule));
      },
    },
    tabs: {
      onUpdated: new Event(), onMoved: new Event(), onRemoved: new Event(), onReplaced: new Event(), onActivated: new Event(), onCreated: new Event(),
      onAttached: new Event(), onDetached: new Event(),
      async get(id) { calls.push(["get", id]); if (!tabData.has(id)) throw new Error("closed"); return { ...tabData.get(id) }; },
      async query(query) {
        if (query.active === true && query.lastFocusedWindow === true) return [...tabData.values()].filter(tab => tab.active).map(({ id, windowId }) => ({ id, windowId }));
        if (Object.keys(query).length === 0) return [...tabData.values()].map(tab => ({ ...tab }));
        if (!Number.isInteger(query.groupId)) throw new Error("outside enumeration forbidden");
        calls.push(["query", query]);
        return [...tabData.values()].filter(tab => tab.groupId === query.groupId && (query.windowId === undefined || tab.windowId === query.windowId)).map(tab => ({ ...tab }));
      },
      async create(options) {
        if (options.active !== false) throw new Error("activation forbidden");
        calls.push(["create", options]);
        const tab = { id: nextTab++, windowId: options.windowId ?? 3, groupId: -1, active: false, url: options.url };
        tabData.set(tab.id, tab);
        return { ...tab };
      },
      async group({ tabIds, groupId }) {
        const id = groupId ?? nextGroup++;
        if (!groups.has(id)) groups.set(id, { id, windowId: tabData.get(tabIds[0]).windowId });
        for (const tabId of tabIds) {
          tabData.get(tabId).groupId = id; tabData.get(tabId).windowId = groups.get(id).windowId;
        }
        calls.push(["group", tabIds, id]);
        return id;
      },
      async ungroup(tabId) { calls.push(["ungroup", tabId]); tabData.get(tabId).groupId = -1; },
      async sendMessage(tabId, message, options = { frameId: 0 }) {
        calls.push(["sentinel", tabId, message, options]);
        const frameId = options.documentId === undefined ? options.frameId ?? 0
          : (await chrome.webNavigation.getAllFrames({ tabId }))?.find(frame => frame.documentId === options.documentId)?.frameId;
        const key = `${tabId}:${frameId}`;
        if (!observations.has(key)) throw new Error("Could not establish connection. Receiving end does not exist.");
        const { operation, ...fields } = message;
        const observation = sentinels.get(key).send(operation, fields);
        if (!observation) throw new Error("Could not establish connection. Receiving end does not exist.");
        if (operation === "sample") observations.set(key, observation);
        return observation;
      },
      async update(id, options) {
        if (!chrome.allowPopupRecovery) throw new Error("focus update forbidden");
        calls.push(["restoreTab", id, options]);
        return {};
      },
      async remove() { throw new Error("tab closing forbidden"); },
    },
    tabGroups: {
      onCreated: new Event(), onRemoved: new Event(), onUpdated: new Event(), onMoved: new Event(),
      async get(id) { if (!groups.has(id)) throw new Error("missing group"); return { ...groups.get(id) }; },
      async update(id, value) { Object.assign(groups.get(id), value); calls.push(["groupUpdate", id, value]); return { ...groups.get(id) }; },
    },
    scripting: { async executeScript(options) {
      calls.push(["inject", options]);
      const frameId = options.target.frameIds?.[0] ?? 0;
      const key = `${options.target.tabId}:${frameId}`;
      const existing = sentinels.get(key)?.send("sample");
      if (existing?.enabled) { observations.set(key, existing); return []; }
      const observer = sentinel({ documentAgeMs, documentId: `doc-${++nextDocument}`, onInteraction: message => {
        observations.set(key, message);
        chrome.runtime.onMessage.emit(message, { id: chrome.runtime.id, tab: { id: options.target.tabId }, frameId });
      } });
      sentinels.set(key, observer);
      observations.set(key, observer.send("sample"));
      return [];
    } },
    webNavigation: { onCreatedNavigationTarget: new Event(), onTabReplaced: new Event(), onCommitted: new Event(), onBeforeNavigate: new Event(), onErrorOccurred: new Event(), onHistoryStateUpdated: new Event(), onReferenceFragmentUpdated: new Event(), async getAllFrames({ tabId }) { return [{ tabId, frameId: 0, url: tabData.get(tabId)?.url ?? "https://example.com/", documentId: tabData.get(tabId)?.documentId ?? `document-${tabId}` }]; } },
    webRequest: { onBeforeRequest: new Event(), onResponseStarted: new Event(), onCompleted: new Event(), onErrorOccurred: new Event() },
    debugger: {
      onEvent: new Event(), onDetach: new Event(),
      attachChild(source, sessionId, targetInfo, beforeUnpaused) {
        const options = autoAttach.get(targetKey(source));
        const waitingForDebugger = !!options?.waitForDebuggerOnStart;
        if (!waitingForDebugger) beforeUnpaused?.();
        this.onEvent.emit(source, "Target.attachedToTarget", { sessionId, targetInfo, waitingForDebugger });
      },
      async attach(target, version) { calls.push(["attach", target, version]); },
      async detach(target) { calls.push(["detach", target]); },
      async sendCommand(target, method, params) {
        calls.push(["cdp", target, method, params]);
        if (method === "Target.setAutoAttach") autoAttach.set(targetKey(target), params);
        if (method === "Page.getFrameTree") return { frameTree: { frame: { id: "root", loaderId: "loader", url: tabData.get(target.tabId)?.url ?? "about:blank" } } };
        if (method === "Page.getLayoutMetrics") return { method, cssVisualViewport: { offsetX: 0, offsetY: 0, scale: 1 } };
        if (method === "Page.createIsolatedWorld") return { executionContextId: 55 };
        if (method === "Runtime.evaluate") return { result: { value: true } };
        return { method };
      },
    },
    action: { onClicked: new Event(),
      async setBadgeText(options) { calls.push(["badge", options]); },
      async setTitle(options) { calls.push(["title", options]); },
    },
    contextMenus: { onClicked: new Event(), create(options) { calls.push(["menu", options]); }, async removeAll() {} },
    alarms: { onAlarm: new Event(), async create(name, options) { calls.push(["alarm", name, options]); } },
    windows: { onFocusChanged: new Event(), onRemoved: new Event(), async update(id, options) {
      if (!chrome.allowPopupRecovery) throw new Error("window focus forbidden");
      calls.push(["restoreWindow", id, options]);
      return {};
    } },
  };
  return chrome;
}
