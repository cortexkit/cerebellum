import { demoPlan, playDemo, PRACTICE_URL } from "./demo-plans.mjs";
import { bounded, DETACH_MS, Refusal } from "./errors.mjs";
import { ServiceContract } from "./contract.mjs";
import { EXTENSION_REVISION } from "./revision.mjs";
import { GROUP_COLOR, GROUP_TITLE } from "./tabs.mjs";

const route = { channel: "demo", epoch: 0 };
const stopped = () => new Refusal("cancelled");

export class Demo {
  constructor(chrome, tabs, agent, bridge) {
    this.chrome = chrome;
    this.tabs = tabs;
    this.agent = agent;
    this.bridge = bridge;
    this.ports = new Map();
  }

  ownPage(sender, path) {
    return sender?.id === this.chrome.runtime.id && sender.frameId === 0 && sender.tab?.id !== undefined
      && sender.url === this.chrome.runtime.getURL(path);
  }

  listen() {
    const { chrome } = this;
    chrome.runtime.onMessage.addListener((message, sender, reply) => {
      if (message?.kind !== "demo-start" || Object.keys(message).length !== 1 || !this.ownPage(sender, "welcome.html")) return;
      void this.open(sender.tab.windowId).then(reply, () => reply(false));
      return true;
    });
    chrome.runtime.onConnect.addListener(port => {
      if (port.name !== "demo-view" || !this.ownPage(port.sender, "demo.html") || !this.session) return;
      const { windowId } = port.sender.tab;
      this.ports.set(windowId, port);
      // Only the list's lifetime signal crosses this port. No action or plan
      // can be requested from it.
      port.onMessage.addListener(() => {});
      port.onDisconnect.addListener(() => {
        if (this.ports.get(windowId) !== port) return;
        this.ports.delete(windowId);
        if (this.session?.panelId === windowId) this.end();
      });
      if (this.session.panelId === windowId) this.show(this.session);
    });
    chrome.windows.onRemoved.addListener(id => {
      if (id === this.session?.panelId || id === this.session?.windowId) this.end();
    });
    chrome.tabs.onRemoved.addListener(id => { if (id === this.session?.tabId) this.end(); });
    chrome.tabs.onUpdated.addListener((id, change) => {
      if (id === this.session?.tabId && "url" in change && change.url !== PRACTICE_URL) this.end();
    });
    for (const event of ["onBeforeNavigate", "onCommitted", "onHistoryStateUpdated", "onReferenceFragmentUpdated"]) {
      chrome.webNavigation[event].addListener(({ tabId, frameId, url, documentId }) => {
        const run = this.session;
        if (tabId !== run?.tabId) return;
        if (frameId !== 0 ? run.documentId : url !== PRACTICE_URL || run.documentId && documentId !== run.documentId) this.end();
      });
    }
  }

  async welcome(reason) {
    if (reason !== "install") return;
    // Chrome calls a Web Store or manually installed signed CRX "normal".
    // A folder loaded in developer mode is "development".
    if ((await this.chrome.management.getSelf()).installType !== "normal") return;
    this.bridge.connect();
    await this.bridge.checking;
    if (this.bridge.epoch === null) await this.chrome.tabs.create({ url: this.chrome.runtime.getURL("welcome.html") });
  }

  async open(welcomeWindowId) {
    if (this.session || this.bridge.epoch !== null) return false;
    const run = { epoch: Symbol("demo"), progress: { step: 1, read: false, result: false, active: true } };
    this.session = run;
    run.opening = this.openWindows(run, welcomeWindowId);
    return run.opening.catch(() => { this.end(); return false; });
  }

  async openWindows(run, welcomeWindowId) {
    const { chrome } = this;
    const source = await chrome.windows.get(welcomeWindowId);
    this.assertRunning(run);
    const left = source.left ?? 0;
    const top = source.top ?? 0;
    const height = Math.min(720, Math.max(580, source.height ?? 660));
    const width = Math.min(770, Math.max(470, (source.width ?? 1040) - 350));
    const practice = await chrome.windows.create({ url: PRACTICE_URL, left, top, width, height });
    run.windowId = practice.id;
    run.tabId = (practice.tabs ?? await chrome.tabs.query({ windowId: practice.id }))[0]?.id;
    if (run.tabId === undefined) throw stopped();
    this.assertRunning(run);
    const panel = await chrome.windows.create({ url: chrome.runtime.getURL("demo.html"), type: "popup", focused: false,
      left: left + width, top, width: 350, height });
    run.panelId = panel.id;
    this.assertRunning(run);
    this.show(run);
    return true;
  }

  show(run, change = {}) {
    Object.assign(run.progress, change);
    try { this.ports.get(run.panelId)?.postMessage(run.progress); } catch { /* The list has closed. */ }
  }

  assertRunning(run) {
    if (this.session !== run || run.halted || run.ending || this.bridge.epoch !== null) throw stopped();
  }

  async checkDocument(run, tab) {
    this.assertRunning(run);
    if (tab.id !== run.tabId || tab.url !== PRACTICE_URL || tab.pendingUrl) throw stopped();
    const frames = await bounded(this.chrome.webNavigation.getAllFrames({ tabId: tab.id }), "dispatch");
    this.assertRunning(run);
    const [main] = frames ?? [];
    if (frames?.length !== 1 || main.frameId !== 0 || !main.documentId || main.url !== PRACTICE_URL || main.errorOccurred
        || run.documentId && main.documentId !== run.documentId) throw stopped();
    run.documentId = main.documentId;
  }

  // Claim the gesture synchronously; another click while the join is in
  // flight is a return, not a second handover.
  toolbar(tab, toolbarClick) {
    const run = this.session;
    if (!run || tab.id !== run.tabId) return false;
    if (run.ending || !toolbarClick) return true;
    if (run.running) this.end(true);
    else {
      run.running = this.drive(run).catch(() => {
        if (!run.halted) this.end();
      });
    }
    return true;
  }

  async drive(run) {
    await run.opening;
    await this.bridge.disconnecting;
    this.assertRunning(run);
    run.record = await this.tabs.joinDemo(run.tabId, tab => this.checkDocument(run, tab), () => this.assertRunning(run));
    this.assertRunning(run);
    const contract = new ServiceContract();
    contract.named(EXTENSION_REVISION);
    this.agent.connect(run.epoch, contract);
    await this.runPlan(run, demoPlan("claim_tab", run.record.handle));
    await playDemo(run.record.handle, PRACTICE_URL, plan => this.runPlan(run, plan), change => {
      this.assertRunning(run);
      this.show(run, change);
    });
  }

  async runPlan(run, plan) {
    const returning = plan.action === "release_tab";
    if (!returning) this.assertRunning(run);
    let state;
    try {
      state = await this.agent.prepare(route, plan, run.epoch, returning ? undefined : tab => this.checkDocument(run, tab));
      if (!returning) this.assertRunning(run);
      const reply = await bounded(this.agent.execute(state), "reply");
      if (reply.results?.some(item => item.error)) throw stopped();
      return reply;
    } catch (error) {
      if (state) await this.agent.cancel(state);
      if (error.attaching && !await bounded(error.attaching, "cancel", DETACH_MS)) throw stopped();
      throw error;
    } finally {
      if (state) await this.agent.finish(state);
    }
  }

  halt(run) {
    run.halted = true;
    for (const state of this.agent.active) {
      if (state.epoch !== run.epoch || state.plan.action === "release_tab") continue;
      state.cancelled = true;
      state.cancelWait?.();
    }
  }

  person(tabId) {
    const run = this.session;
    if (run?.tabId !== tabId || run.halted || run.ending) return;
    this.halt(run);
    this.show(run, { step: 6 });
  }

  withdraw(tabId, record, replacement) {
    const run = this.session;
    if (run?.tabId !== tabId || !record?.demoGroup) return;
    if (replacement !== undefined) run.tabId = replacement;
    this.end(replacement === undefined);
  }

  end(returned = false) { void this.stop(returned)?.catch(() => {}); }

  stop(returned = false) {
    const run = this.session;
    if (!run) return;
    if (run.ending) return run.ending;
    this.halt(run);
    run.ending = Promise.resolve().then(async () => {
      await run.opening?.catch(() => {});
      await run.running;
      for (const state of this.agent.active) {
        if (state.epoch !== run.epoch) continue;
        await this.agent.cancel(state);
        await this.agent.finish(state);
        if (state.attached || state.attachSettled === false) throw stopped();
      }
      const group = run.record?.demoGroup;
      const record = this.tabs.tabs.get(run.tabId);
      if (group && record?.demoGroup === group && this.agent.claims.has(run.tabId)) {
        // The same release action confirms Chrome's return without closing the tab.
        await this.runPlan(run, demoPlan("release_tab", record.handle)).catch(() => {});
      }
      if (this.agent.connectionEpoch === run.epoch) await this.agent.disconnect();
      if (group) {
        // Cancellation can arrive between Chrome grouping the tab and the
        // claim. Only the exact demo member can need an unclaimed return.
        const tab = await this.chrome.tabs.get(run.tabId).catch(() => null);
        if (tab?.groupId === group.id && this.tabs.groups.keeps(group) && group.demoTab === run.tabId) {
          await this.chrome.tabs.ungroup(run.tabId);
        }
        this.tabs.groups.forget(group);
        if (this.tabs.tabs.get(run.tabId)?.demoGroup === group) await this.tabs.withdraw(run.tabId);
      }
      this.show(run, { step: returned ? 7 : 0, active: false });
      this.ports.delete(run.panelId);
      this.session = null;
    }).catch(error => {
      // Do not admit real plans after an unconfirmed cleanup. A later
      // connection can retry releasing the same demo custody.
      run.ending = null;
      throw error;
    });
    return run.ending;
  }

  // Chrome's ids cannot identify a previous browser session. Real handovers
  // have already been cleared, so this exact practice address can be returned
  // from a restored Fonso group without withdrawing a live handover.
  async browserStarted() {
    await this.stop();
    const groups = await this.chrome.tabGroups.query({ title: GROUP_TITLE, color: GROUP_COLOR });
    for (const group of groups) {
      const tabs = await this.chrome.tabs.query({ groupId: group.id, url: PRACTICE_URL });
      for (const tab of tabs) if (tab.url === PRACTICE_URL && tab.groupId === group.id) await this.chrome.tabs.ungroup(tab.id);
    }
  }
}
