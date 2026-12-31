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

// This extension has no "tabs" permission, so Chrome tells it a tab's address
// only if a host permission covers the page, which none does for blank pages,
// files and Chrome's own pages.
function withheldAddress(tab) {
  if (!/^https?:/.test(tab.url ?? "")) delete tab.url;
  return tab;
}

export function fakeChrome({ documentAgeMs, os = "linux", wallFractionMs, pageGlobals } = {}) {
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
  const forgetPage = id => {
    for (const key of [...sentinels.keys()]) if (key.startsWith(`${id}:`)) { sentinels.delete(key); observations.delete(key); }
  };
  // Chrome answers when the load starts. Until the new page commits, the tab is
  // loading, no longer discarded, and has no frames.
  const load = id => {
    const tab = tabData.get(id);
    const report = change => { Object.assign(tab, change); chrome.tabs.onUpdated.emit(id, change, { ...tab }); };
    tab.frameless = true;
    report({ discarded: false, status: "loading" });
    setTimeout(() => {
      if (tabData.get(id) !== tab) return;
      forgetPage(id);
      delete tab.frameless;
      tab.documentId = `reloaded-${++nextDocument}`;
      chrome.webNavigation.onCommitted.emit({ tabId: id, frameId: 0, url: tab.url ?? "https://example.com/", documentId: tab.documentId, transitionType: "reload" });
      report({ status: "complete" });
    }, 60);
  };
  const windowIds = () => new Set([...tabData.values()].map(tab => tab.windowId));
  const chrome = {
    // The window Chrome falls back to when a call names none.
    currentWindow: 3,
    // Windows without a tab strip that can group, such as an installed app's.
    groupless: new Set(),
    // The person moves a whole group, by its label, to another window. Chrome
    // keeps the group's id and members, and reports a removal and a creation.
    moveGroup(id, windowId) {
      const group = groups.get(id);
      const members = [...tabData.values()].filter(tab => tab.groupId === id);
      const oldWindowId = group.windowId;
      chrome.tabGroups.onRemoved.emit({ ...group });
      for (const tab of members) chrome.tabs.onDetached.emit(tab.id, { oldWindowId, oldPosition: 0 });
      group.windowId = windowId;
      for (const tab of members) tab.windowId = windowId;
      chrome.tabGroups.onCreated.emit({ ...group });
      for (const tab of members) chrome.tabs.onAttached.emit(tab.id, { newWindowId: windowId, newPosition: 0 });
    },
    // A tab changes groups in one step. Chrome still reports it as leaving
    // its group first, and no lookup finds it outside a group.
    regroup(tabId, groupId) {
      const tab = tabData.get(tabId);
      const old = { ...tab, groupId: -1 };
      const oldWindowId = tab.windowId;
      Object.assign(tab, { groupId, windowId: groups.get(groupId).windowId });
      chrome.tabs.onUpdated.emit(tabId, { groupId: -1 }, old);
      if (tab.windowId !== oldWindowId) {
        chrome.tabs.onDetached.emit(tabId, { oldWindowId, oldPosition: 0 });
        chrome.tabs.onAttached.emit(tabId, { newWindowId: tab.windowId, newPosition: 0 });
      }
      chrome.tabs.onUpdated.emit(tabId, { groupId }, { ...tab });
    },
    // Chrome gives a tab a new id and a new page in the same place. `before`
    // runs before the event, for what Chrome may report about the new id first.
    replaceTab(oldId, newId, { before, ...change } = {}) {
      const tab = { ...tabData.get(oldId), id: newId, documentId: `document-${newId}`, ...change };
      tabData.delete(oldId);
      forgetPage(oldId);
      tabData.set(newId, tab);
      before?.(tab);
      chrome.tabs.onReplaced.emit(newId, oldId);
    },
    // Chrome throws a background tab's page away to save memory, and tells it in
    // this order. The tab keeps its place, group and address. Chrome 159 gives
    // it a new id and lists no frames for it. With Chrome's WebContentsDiscard
    // feature the tab keeps its id and has an empty document.
    discardTab(id, newId = id) {
      const unloaded = { discarded: true, status: "unloaded" };
      if (newId === id) {
        forgetPage(id);
        Object.assign(tabData.get(id), unloaded, { documentId: `discarded-${id}` });
      } else {
        chrome.replaceTab(id, newId, { ...unloaded, frameless: true });
        chrome.webNavigation.onTabReplaced.emit({ replacedTabId: id, tabId: newId });
      }
      chrome.tabs.onUpdated.emit(newId, unloaded, { ...tabData.get(newId) });
    },
    // The tab's main frame gets a new document.
    commit(id, url) {
      const tab = tabData.get(id);
      chrome.webNavigation.onBeforeNavigate.emit({ tabId: id, frameId: 0, url, timeStamp: Date.now() });
      forgetPage(id);
      Object.assign(tab, { url, documentId: `committed-${++nextDocument}` });
      chrome.webNavigation.onCommitted.emit({ tabId: id, frameId: 0, url, documentId: tab.documentId, transitionType: "link", timeStamp: Date.now() });
    },
    // A tab's embedded frame with a loaded page.
    embed(tabId, frameId, url) {
      const tab = tabData.get(tabId);
      (tab.children ??= new Map()).set(frameId, { frameId, parentFrameId: 0, url, documentId: `embedded-${++nextDocument}`, errorOccurred: false });
    },
    // A client stopped a frame's request: one of our rules, Fetch or another
    // extension. Chrome reports the request and, some 10 to 80 ms later, the
    // navigation. It then shows its error page in the frame, which can't have an
    // observer, and there is no commit event. In an embedded frame that a
    // redirect took to the address, Chrome 156 gives only the origin in the
    // navigation error and the frame list. Without `method`, no request is
    // reported. The error page can be there some ms (`reportedAfter`) before
    // the navigation's report arrives.
    stopLoad(tabId, frameId, url, { method = "GET", redirected = false, at = Date.now(), navigationAt = at + 20, reportedAfter = 0, requestUrl = url, error = "net::ERR_BLOCKED_BY_CLIENT" } = {}) {
      // The extension listens only for the requests of embedded frames.
      if (method && frameId !== 0) chrome.webRequest.onErrorOccurred.emit({ tabId, frameId, url: requestUrl, method, type: "sub_frame", timeStamp: at, error });
      setTimeout(() => {
        const tab = tabData.get(tabId);
        const shown = redirected && frameId !== 0 ? `${new URL(url).origin}/` : url;
        const documentId = `error-${++nextDocument}`;
        for (const known of [observations, sentinels]) known.delete(`${tabId}:${frameId}`);
        if (frameId === 0) Object.assign(tab, { url: shown, documentId, errorOccurred: true });
        else (tab.children ??= new Map()).set(frameId, { frameId, parentFrameId: 0, url: shown, documentId, errorOccurred: true });
        const report = () => chrome.webNavigation.onErrorOccurred.emit({ tabId, frameId, url: shown, documentId, timeStamp: navigationAt, error });
        if (reportedAfter) setTimeout(report, reportedAfter);
        else report();
      }, 10);
    },
    // Every tab closed or left: Chrome removes an empty group.
    removeGroup(id) {
      const group = groups.get(id);
      groups.delete(id);
      chrome.tabGroups.onRemoved.emit({ ...group });
    },
    calls, tabData, groups, observations, ports, sentinels,
    now: () => performance.timeOrigin + performance.now(),
    input(tabId, event, frameId = 0) { return sentinels.get(`${tabId}:${frameId}`)?.event({ isTrusted: true, ...event }); },
    // The page's events for a mouse command on `target`, as Chrome 156 and 159
    // send them. The click on a label is forwarded to its `control` as a second
    // trusted click with the time, point and detail of the first. A changed
    // checkbox or radio then sends a plain `input` with the current time.
    // `before(kind)` runs before each of them.
    mouseEvents(tabId, params, { target = { localName: "button" }, control, before } = {}) {
      const at = { clientX: params.x, clientY: params.y, button: 0 };
      const send = (type, node, fields) => { before?.(type, node); chrome.inputFromCommand(tabId, params, { type, target: node, ...at, ...fields }); };
      if (params.type === "mousePressed") {
        for (const type of ["pointerdown", "mousedown"]) send(type, target);
        return;
      }
      for (const type of ["pointerup", "mouseup"]) send(type, target);
      send("click", target, { detail: 1 });
      if (control) send("click", control, { detail: 1 });
      if (["checkbox", "radio"].includes((control ?? target).type)) chrome.input(tabId, { type: "input", target: control ?? target });
    },
    inputFromCommand(tabId, params, event, frameId = 0) {
      const observer = sentinels.get(`${tabId}:${frameId}`);
      return observer?.event({ isTrusted: true, timeStamp: observer.eventTimestamp(params.timestamp), ...event });
    },
    runtime: {
      id: "test-extension", onMessage: new Event(), onConnect: new Event(), onStartup: new Event(), onInstalled: new Event(),
      getURL: path => `chrome-extension://test-extension/${path}`,
      async getPlatformInfo() { calls.push(["platformInfo"]); return { os }; },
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
      async get(id) { calls.push(["get", id]); if (!tabData.has(id)) throw new Error("closed"); return withheldAddress({ ...tabData.get(id) }); },
      async query(query) {
        if (query.active === true && query.lastFocusedWindow === true) return [...tabData.values()].filter(tab => tab.active).map(({ id, windowId }) => ({ id, windowId }));
        if (Object.keys(query).length === 0) return [...tabData.values()].map(tab => ({ ...tab }));
        if (!Number.isInteger(query.groupId)) throw new Error("outside enumeration forbidden");
        calls.push(["query", query]);
        return [...tabData.values()].filter(tab => tab.groupId === query.groupId && (query.windowId === undefined || tab.windowId === query.windowId)).map(tab => ({ ...tab }));
      },
      async create(options) {
        if (options.active !== false) throw new Error("activation forbidden");
        if (options.windowId !== undefined && !windowIds().has(options.windowId)) throw new Error(`No window with id: ${options.windowId}.`);
        if (options.openerTabId !== undefined && options.windowId !== tabData.get(options.openerTabId)?.windowId) throw new Error("Tab opener must be in the same window as the updated tab.");
        calls.push(["create", options]);
        const tab = { id: nextTab++, windowId: options.windowId ?? 3, groupId: -1, active: false, url: options.url };
        tabData.set(tab.id, tab);
        return { ...tab };
      },
      // As Chrome's own tabs.group does: a group id is refused if no window has
      // it and can't be combined with createProperties; a new group is made in
      // createProperties.windowId, or else in the current window whatever window
      // the tab is in; and a tab from another window is moved to the group's.
      // No test but the pop-up ones may move a tab, so any other move throws.
      async group({ tabIds, groupId, createProperties }) {
        if (groupId !== undefined && createProperties) throw new Error("Cannot specify 'createProperties' along with a 'groupId'.");
        if (groupId !== undefined && !groups.has(groupId)) throw new Error(`No group with id: ${groupId}.`);
        const windowId = groupId === undefined ? createProperties?.windowId ?? chrome.currentWindow : groups.get(groupId).windowId;
        if (!windowIds().has(windowId)) throw new Error(`No window with id: ${windowId}.`);
        if (chrome.groupless.has(windowId)) throw new Error("Grouping is not supported by tabs in this window.");
        for (const tabId of tabIds) {
          if (!tabData.has(tabId)) throw new Error(`No tab with id: ${tabId}.`);
          if (tabData.get(tabId).windowId !== windowId && !chrome.allowPopupRecovery) throw new Error(`moving tab ${tabId} to window ${windowId} forbidden`);
        }
        const id = groupId ?? nextGroup++;
        if (groupId === undefined) groups.set(id, { id, windowId });
        for (const tabId of tabIds) Object.assign(tabData.get(tabId), { groupId: id, windowId });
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
        if (options.url === "about:blank" && Object.keys(options).length === 1) { calls.push(["leavePage", id]); chrome.commit(id, "about:blank"); return {}; }
        if (!chrome.allowPopupRecovery) throw new Error("focus update forbidden");
        calls.push(["restoreTab", id, options]);
        return {};
      },
      async reload(id) { calls.push(["reload", id]); load(id); },
      async remove() { throw new Error("tab closing forbidden"); },
    },
    tabGroups: {
      onCreated: new Event(), onRemoved: new Event(), onUpdated: new Event(), onMoved: new Event(),
      async query({ title, color }) { return [...groups.values()].filter(group => group.title === title && group.color === color); },
      async get(id) { if (!groups.has(id)) throw new Error(`No group with id: ${id}.`); return { ...groups.get(id) }; },
      async update(id, value) { Object.assign(groups.get(id), value); calls.push(["groupUpdate", id, value]); return { ...groups.get(id) }; },
    },
    scripting: { async executeScript(options) {
      calls.push(["inject", options]);
      const frames = await chrome.webNavigation.getAllFrames({ tabId: options.target.tabId });
      const named = options.target.documentIds?.[0];
      const frameId = options.target.frameIds?.[0] ?? frames.find(frame => frame.documentId === named)?.frameId ?? 0;
      if (frames.find(frame => frame.frameId === frameId)?.errorOccurred) throw new Error(`Frame with ID ${frameId} is showing error page`);
      const key = `${options.target.tabId}:${frameId}`;
      const existing = sentinels.get(key)?.send("sample");
      if (existing?.enabled) { observations.set(key, existing); return []; }
      const observer = sentinel({ globals: pageGlobals, documentAgeMs, wallFractionMs, documentId: `doc-${++nextDocument}`, onInteraction: message => {
        observations.set(key, message);
        chrome.runtime.onMessage.emit(message, { id: chrome.runtime.id, tab: { id: options.target.tabId }, frameId });
      } });
      sentinels.set(key, observer);
      observations.set(key, observer.send("sample"));
      return [];
    } },
    webNavigation: { onCreatedNavigationTarget: new Event(), onTabReplaced: new Event(), onCommitted: new Event(), onBeforeNavigate: new Event(), onErrorOccurred: new Event(), onHistoryStateUpdated: new Event(), onReferenceFragmentUpdated: new Event(), async getAllFrames({ tabId }) {
      const tab = tabData.get(tabId);
      if (tab?.frameless) return [];
      return [{ tabId, frameId: 0, parentFrameId: -1, url: tab?.url ?? "https://example.com/", documentId: tab?.documentId ?? `document-${tabId}`, errorOccurred: !!tab?.errorOccurred },
        ...[...tab?.children?.values() ?? []].map(frame => ({ tabId, ...frame }))];
    } },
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
        // Entry 8 is the tab's current page.
        if (method === "Page.getNavigationHistory") return { currentIndex: 1, entries: [{ id: 5, url: "https://example.com/before" }, { id: 8, url: tabData.get(target.tabId).url ?? "about:blank" }, { id: 9, url: "https://example.com/after" }] };
        if (method === "Page.navigateToHistoryEntry" && tabData.get(target.tabId).frameless) load(target.tabId);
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
