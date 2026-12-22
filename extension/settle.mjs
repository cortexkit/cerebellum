import { commandFailed } from "./command-errors.mjs";
import { bounded, Refusal } from "./errors.mjs";

const NON_BLOCKING = new Set(["WebSocket", "EventSource"]);

export class SettleTabReadFailure extends Refusal {
  constructor() { super("tab_not_in_agent_group", "hand the tab over using the Alfonso extension"); }
}

// `unfinished` is how many requests may still run on a quiet page. One allows
// for a page that always keeps a long request open.
export function watchNetwork(chrome, target, includeDocuments = false, unfinished = 1) {
  const active = new Map();
  let quietSince = null;
  let overflow = false;
  const busy = now => [...active.values()].some(({ document }) => document)
    || [...active.values()].filter(({ at, persistent }) => !persistent && now - at < 3000).length > unfinished;
  const observe = (source, method, event) => {
    if (source.tabId !== target.tabId || source.sessionId) return;
    if (method === "Network.requestWillBeSent") {
      if (!active.has(event.requestId)) {
        if (active.size >= 2048) overflow = true;
        if (!overflow) active.set(event.requestId, { at: performance.now(), persistent: NON_BLOCKING.has(event.type), document: includeDocuments && event.type === "Document" });
      }
      if (busy(performance.now())) quietSince = null;
    } else if (method === "Network.responseReceived") {
      const request = active.get(event.requestId);
      if (request && NON_BLOCKING.has(event.type)) request.persistent = true;
    } else if (method === "Network.loadingFinished" || method === "Network.loadingFailed") {
      active.delete(event.requestId);
    }
  };
  chrome.debugger.onEvent.addListener(observe);
  return {
    ready: async ms => {
      try { return await bounded(chrome.debugger.sendCommand(target, "Network.enable", {}), "reply", ms); }
      catch (error) { throw commandFailed("Network.enable", error); }
    },
    quiet(now) { return !overflow && !busy(now) ? quietSince ??= now : (quietSince = null); },
    reset() { quietSince = null; },
    close() { chrome.debugger.onEvent.removeListener(observe); },
  };
}

export async function settlePage(chrome, target, { ms, quiet_ms }, guard, { network: observed, observeTab } = {}) {
  const end = performance.now() + ms;
  const network = observed ?? watchNetwork(chrome, target);
  try {
    await guard();
    if (performance.now() >= end) return { settled: false };
    if (!observed) await network.ready(Math.max(1, end - performance.now()));
    while (performance.now() < end) {
      await guard();
      let tab;
      try { tab = await chrome.tabs.get(target.tabId); }
      catch {
        observeTab?.(target.tabId);
        throw new SettleTabReadFailure();
      }
      observeTab?.(target.tabId, tab);
      const now = performance.now();
      if (tab.status !== "complete") network.reset();
      const quietSince = tab.status === "complete" ? network.quiet(now) : null;
      if (quietSince !== null && now - quietSince >= quiet_ms && now < end) return { settled: true };
      await new Promise(resolve => setTimeout(resolve, Math.max(0, Math.min(25, end - now))));
    }
    return { settled: false };
  } finally {
    if (!observed) network.close();
  }
}
