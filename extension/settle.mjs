import { bounded } from "./errors.mjs";

const NON_BLOCKING = new Set(["WebSocket", "EventSource"]);

export async function settlePage(chrome, target, { ms, quiet_ms }, guard) {
  const end = performance.now() + ms;
  const active = new Map();
  let quietSince = null;
  let overflow = false;
  const busy = now => [...active.values()].filter(({ at, persistent }) => !persistent && now - at < 3000).length > 1;
  const observe = (source, method, event) => {
    if (source.tabId !== target.tabId || source.sessionId) return;
    if (method === "Network.requestWillBeSent") {
      if (!active.has(event.requestId)) {
        if (active.size >= 2048) overflow = true;
        if (!overflow) active.set(event.requestId, { at: performance.now(), persistent: NON_BLOCKING.has(event.type) });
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
  try {
    await guard();
    if (performance.now() >= end) return { settled: false };
    await bounded(chrome.debugger.sendCommand(target, "Network.enable", {}), "reply", Math.max(1, end - performance.now()));
    while (performance.now() < end) {
      await guard();
      const tab = await chrome.tabs.get(target.tabId);
      const now = performance.now();
      if (tab.status !== "complete" || busy(now) || overflow) quietSince = null;
      else quietSince ??= now;
      if (quietSince !== null && now - quietSince >= quiet_ms && now < end) return { settled: true };
      await new Promise(resolve => setTimeout(resolve, Math.max(0, Math.min(25, end - now))));
    }
    return { settled: false };
  } finally {
    chrome.debugger.onEvent.removeListener(observe);
  }
}
