import { AgentTabs } from "./tabs.mjs";
import { InteractionEpochs } from "./epochs.mjs";
import { Agent } from "./agent.mjs";
import { NativeBridge } from "./native.mjs";
import { BrowserEvents } from "./events.mjs";
import { bounded } from "./errors.mjs";
import { DocumentPeers } from "./document-peers.mjs";
import { handoverFailure } from "./handover-text.mjs";
import { Demo } from "./demo.mjs";

export function start(chrome) {
  const handoverFailed = async (tabId, error) => {
    const { sentence, expected, cause } = handoverFailure(error);
    // Chrome lists every console.error as an extension error, so a refusal
    // that needs no repair is logged as information.
    console[expected ? "info" : "error"](`Handing the tab to a Fonso failed: ${cause}`);
    // Without a tab id Chrome would mark the button in every tab.
    if (tabId === undefined) return;
    // A toolbar click has no reply channel. Keep the failure visible on that
    // tab until another handover succeeds, rather than leaving a silent group.
    await Promise.allSettled([
      chrome.action.setBadgeText({ tabId, text: "!" }),
      chrome.action.setTitle({ tabId, title: sentence }),
    ]);
  };
  let agent, demo;
  const tabs = new AgentTabs(chrome, (tabId, record) => {
    peers.withdraw(tabId);
    agent?.withdraw(tabId, record);
    demo?.withdraw(tabId, record);
  }, tabId => epochs.install(tabId), (removedId, record, addedId) => {
    peers.withdraw(removedId);
    agent?.replace(addedId, removedId, record);
    demo?.withdraw(removedId, record, addedId);
  });
  const peers = new DocumentPeers(chrome, tabs);
  peers.listen();
  const epochs = new InteractionEpochs(chrome, tabs, tabId => demo?.person(tabId));
  agent = new Agent(chrome, tabs, epochs, peers);
  const bridge = new NativeBridge(chrome, agent, {
    beforeConnect: () => demo.stop(),
    ownsOfflineAgent: () => !!demo.session && agent.connectionEpoch === demo.session.epoch,
  });
  demo = new Demo(chrome, tabs, agent, bridge);
  demo.listen();
  const events = new BrowserEvents(chrome, tabs, epochs, agent, handoverFailed);
  events.listen();
  let startup;
  const toggle = async (tab, toolbarClick) => {
    if (!tab?.id) return;
    if (startup) await startup;
    if (demo.toolbar(tab, toolbarClick)) return;
    events.remember(tab);
    const handed = await tabs.toggle(tab.id);
    if (handed) await epochs.install(tab.id);
    await chrome.action.setBadgeText({ tabId: tab.id, text: "" });
    await chrome.action.setTitle({ tabId: tab.id, title: "Hand this tab to a Fonso / take it back" });
  };
  const handover = (tab, toolbarClick) => { void toggle(tab, toolbarClick).catch(error => handoverFailed(tab?.id, error)); };
  chrome.action.onClicked.addListener(tab => handover(tab, true));
  chrome.contextMenus.onClicked.addListener((info, tab) => {
    if (info.menuItemId === "agent-handover") handover(tab);
  });
  const menu = async () => {
    await chrome.contextMenus.removeAll();
    chrome.contextMenus.create({ id: "agent-handover", title: "Hand tab to a Fonso / take it back", contexts: ["all"] });
  };
  chrome.runtime.onInstalled.addListener(({ reason } = {}) => {
    void menu().catch(() => {});
    void initialized.then(() => demo.welcome(reason)).catch(() => {});
  });
  const connect = () => {
    if (startup) return startup.then(() => bridge.connect()).catch(() => {});
    else bridge.connect();
  };
  chrome.alarms.onAlarm.addListener(alarm => { if (alarm.name === "agent-reconnect") connect(); });
  chrome.runtime.onStartup.addListener(() => {
    // Let go of restored practice tabs before there can be any new handovers.
    startup ??= tabs.startedBrowser().then(() => demo.browserStarted());
    void connect();
  });
  const initialized = tabs.ready.then(async () => {
    // Remember ids so a script popup that steals focus can return the person to
    // their previous tab/window. No outside URL, title or page text is retained.
    const active = await chrome.tabs.query({ active: true, lastFocusedWindow: true });
    for (const tab of active) events.remember({ id: tab.id, windowId: tab.windowId, active: true });
    for (const [tabId, record] of [...tabs.tabs]) {
      await tabs.eligible(tabId, record);
      if (tabs.tabs.get(tabId) !== record) continue;
      // A forcibly stopped worker may leave its extension-owned attachment alive.
      // Detach only recorded group members, never enumerate debugger targets.
      await bounded(chrome.debugger.detach({ tabId }), "cancel").catch(() => {});
      if (tabs.tabs.get(tabId) !== record) continue;
      await epochs.install(tabId);
    }
  }).catch(() => {}).then(connect);
  return { tabs, epochs, agent, bridge, events, peers, demo };
}

if (globalThis.chrome?.runtime?.id) start(globalThis.chrome);
