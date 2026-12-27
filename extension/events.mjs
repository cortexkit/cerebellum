import { BLOCKED_BY_CLIENT } from "./error-page.mjs";

export class BrowserEvents {
  constructor(chrome, tabs, epochs, agent, handoverFailed = (_tabId, error) => console.error(`Handing the tab to a Fonso failed: ${error?.reason ?? error?.name}`)) {
    this.chrome = chrome;
    this.tabs = tabs;
    this.epochs = epochs;
    this.agent = agent;
    this.handoverFailed = handoverFailed;
    this.activeTabs = new Map();
    this.focusedWindow = null;
    this.popupSources = new Map();
    this.popupTasks = new Map();
  }

  remember(tab) {
    if (tab?.active) {
      this.activeTabs.set(tab.windowId, tab.id);
      this.focusedWindow = tab.windowId;
    }
  }

  listen() {
    this.chrome.tabs.onUpdated.addListener((tabId, change, tab) => {
      const groupId = Number.isInteger(tab?.groupId) ? tab.groupId : change.groupId;
      if (!Number.isInteger(groupId)) return;
      const inGroup = this.tabs.groups.has(groupId);
      const knownMember = this.agent.isGroupHintTab(tabId);
      const record = this.tabs.tabs.get(tabId);
      const changed = !!record && (!inGroup || groupId !== record.groupId);
      if (changed || inGroup !== knownMember || ("groupId" in change && (inGroup || knownMember))) this.tabs.membershipHint();
      const source = "groupId" in change ? "tabs.onUpdated:groupId" : "tabs.onUpdated:tab";
      if (changed) this.recheck(tabId, source);
      if (inGroup && (!record || this.tabs.adopting.has(tabId))) {
        void this.tabs.adoptMember(tabId, source).catch(error => this.handoverFailed(tabId, error));
      }
    });
    // Events can signal a custody break even if the tab returns before we
    // reconcile. They never authorize membership or delivery of input.
    this.chrome.tabs.onMoved.addListener((tabId, { windowId } = {}) => {
      if (windowId === undefined || this.tabs.groups.hasWindow(windowId)) this.tabs.membershipHint();
      void this.tabs.reconcile("tabs.onMoved").catch(error => this.handoverFailed(tabId, error));
    });
    this.chrome.tabs.onAttached.addListener((tabId, { newWindowId }) => {
      if (this.tabs.groups.hasWindow(newWindowId) || this.agent.isGroupHintTab(tabId)) this.tabs.membershipHint();
      // The tab is in another window now, alone or with its whole group.
      this.recheck(tabId, "tabs.onAttached");
    });
    this.chrome.tabs.onDetached.addListener((_tabId, { oldWindowId }) => {
      if (this.tabs.groups.hasWindow(oldWindowId)) this.tabs.membershipHint();
    });
    this.chrome.tabGroups.onUpdated.addListener(({ id }) => {
      const group = this.tabs.groups.get(id);
      if (!group) return;
      this.tabs.membershipHint();
      this.tabs.touched(group);
      void this.tabs.reconcile("tabGroups.onUpdated").catch(error => this.handoverFailed(undefined, error));
    });
    this.chrome.tabGroups.onMoved.addListener(({ id }) => {
      const group = this.tabs.groups.get(id);
      if (!group) return;
      this.tabs.membershipHint();
      this.tabs.touched(group);
    });
    this.chrome.tabGroups.onCreated.addListener(({ id, windowId }) => {
      const group = this.tabs.groups.get(id);
      if (group || this.tabs.groups.hasWindow(windowId)) this.tabs.membershipHint();
      // Chrome also reports a group that arrived in another window as created.
      if (group) void this.tabs.refreshGroup(group);
    });
    this.chrome.tabs.onRemoved.addListener(tabId => {
      if (this.agent.isGroupHintTab(tabId)) this.tabs.membershipHint();
      this.tabs.forgetCreated(tabId);
      this.agent.noteStop(tabId, "tab_closed");
      this.tabs.withdraw(tabId);
      for (const [windowId, active] of this.activeTabs) if (active === tabId) this.activeTabs.delete(windowId);
    });
    this.chrome.tabs.onReplaced.addListener((addedTabId, removedTabId) => {
      this.tabs.forgetCreated(removedTabId);
      // Chrome replaces a tab without an onRemoved event. A recorded tab keeps
      // its handle and claim under the new id. Otherwise revoke the old
      // identity and its plan before adopting eligible members.
      if (this.agent.isGroupHintTab(removedTabId) || this.agent.isGroupHintTab(addedTabId)) this.tabs.membershipHint();
      for (const [windowId, active] of this.activeTabs) if (active === removedTabId) this.activeTabs.delete(windowId);
      if (this.tabs.replace(addedTabId, removedTabId, id => this.agent.claims.has(id), "tabs.onReplaced")) return;
      this.agent.noteStop(removedTabId, "tab_replaced");
      this.tabs.withdraw(removedTabId);
      void this.tabs.reconcile("tabs.onReplaced").catch(error => this.handoverFailed(removedTabId, error));
    });
    this.chrome.tabGroups.onRemoved.addListener(({ id }) => {
      const group = this.tabs.groups.get(id);
      if (!group) return;
      this.tabs.membershipHint();
      void this.tabs.groupRemoved(group);
    });
    this.chrome.tabs.onActivated.addListener(info => {
      // Selection is not a person-input count, but an unobserved blank tab may
      // no longer use the narrow first-hop exception once someone selects it.
      this.agent.blankNavigations.delete(info.tabId);
      this.agent.emptied.delete(info.tabId);
      const popup = this.popupSources.get(info.tabId);
      if (popup) {
        popup.activated = true;
        this.agent.popupFlags.add(popup.openerTabId);
        return;
      }
      this.lastActivation = { tabId: info.tabId, windowId: info.windowId, previousTab: this.activeTabs.get(this.focusedWindow), previousWindow: this.focusedWindow };
      this.activeTabs.set(info.windowId, info.tabId);
    });
    this.chrome.windows.onFocusChanged.addListener(windowId => {
      if (windowId >= 0 && ![...this.popupSources.values()].some(popup => popup.windowId === windowId)) {
        this.lastFocus = { windowId, previousWindow: this.focusedWindow };
        this.focusedWindow = windowId;
      }
    });
    this.chrome.windows.onRemoved.addListener(windowId => {
      if (!this.tabs.groups.hasWindow(windowId)) return;
      this.tabs.membershipHint();
      void this.tabs.refreshGroups().catch(() => {});
    });
    this.chrome.tabs.onCreated.addListener(tab => {
      // The creation event may precede Chrome assigning the group ID.
      const unassigned = !Number.isInteger(tab.groupId) || tab.groupId === -1;
      if (this.tabs.groups.has(tab.groupId) || (unassigned && this.tabs.groups.hasWindow(tab.windowId))) this.tabs.membershipHint();
      if (!this.tabs.tabs.has(tab.openerTabId)) return;
      const owner = this.popupOwner(tab.id, tab.openerTabId);
      if (!owner) return;
      this.notePopup(tab.id, tab.openerTabId, owner, tab.windowId, tab.active);
      void this.handleCreated(tab.id);
    });
    this.chrome.webNavigation.onCreatedNavigationTarget.addListener(info => {
      if (!this.tabs.tabs.has(info.sourceTabId)) return;
      this.agent.popupNavigationRules.active?.notePopup(info.sourceTabId, info.tabId);
      const owner = this.popupOwner(info.tabId, info.sourceTabId);
      if (!owner) return;
      this.notePopup(info.tabId, info.sourceTabId, owner);
      void this.handleCreated(info.tabId);
    });
    this.chrome.webNavigation.onTabReplaced.addListener(({ replacedTabId, tabId }) => {
      if (this.agent.isGroupHintTab(replacedTabId) || this.agent.isGroupHintTab(tabId)) this.tabs.membershipHint();
    });
    this.chrome.webNavigation.onBeforeNavigate.addListener(info => {
      if (!this.tabs.tabs.has(info.tabId)) return;
      const navigation = this.agent.navigation.get(info.tabId);
      if (navigation && navigation.state.epoch === this.agent.connectionEpoch && navigation.deadline >= Date.now() && navigation.frameId === info.frameId && !navigation.started && (!info.url || info.url === navigation.url)) {
        navigation.started = true;
        this.epochs.navigationStarted(info, "agent");
        return;
      }
      if (info.frameId === 0 && info.url && info.url !== "about:blank") this.agent.blankNavigations.delete(info.tabId);
      if (info.frameId === 0) this.agent.emptied.delete(info.tabId);
      const source = this.agent.noteClickNavigation(info) ? "click" : this.epochs.bump(info.tabId, info.frameId) ? "counted" : undefined;
      this.epochs.navigationStarted(info, source);
    });
    this.chrome.webNavigation.onCommitted.addListener(info => {
      if (!this.tabs.tabs.has(info.tabId)) return;
      this.agent.noteClickCommit(info);
      this.epochs.navigationCommitted(info);
      if (info.frameId === 0) Object.assign(this.epochs.record(info.tabId), { loadBlocked: false, requestBlockedAt: undefined });
      const navigation = this.agent.navigation.get(info.tabId);
      if (navigation?.started && navigation.state.epoch === this.agent.connectionEpoch && navigation.deadline >= Date.now() && navigation.frameId === info.frameId) this.agent.navigation.delete(info.tabId);
      // A commit invalidates document continuity. Whether the person caused it
      // was decided by navigationCommitted above.
      void this.epochs.committed(info.tabId, info.frameId, info.documentId).catch(() => {});
    });
    for (const event of ["onHistoryStateUpdated", "onReferenceFragmentUpdated"]) {
      this.chrome.webNavigation[event].addListener(info => {
        if (this.tabs.tabs.has(info.tabId)) this.epochs.addressChangedInPage(info);
      });
    }
    this.chrome.webNavigation.onErrorOccurred.addListener(info => {
      if (this.agent.navigation.get(info.tabId)?.frameId === info.frameId) this.agent.navigation.delete(info.tabId);
      // Remembered so a later read of the error page can say why it is there.
      // A cancelled navigation leaves the page as it was. A block that our
      // rules can't have made, such as an ad blocker's in another tab, is about
      // a page the person opened, so it must not be named as ours.
      if (info.frameId === 0 && info.error !== "net::ERR_ABORTED" && this.tabs.tabs.has(info.tabId)) {
        const record = this.epochs.record(info.tabId);
        record.loadBlocked = info.error === BLOCKED_BY_CLIENT && !!this.agent.popupNavigationRules.active?.couldBlock(info.tabId, info.url);
        if (info.error !== BLOCKED_BY_CLIENT) record.requestBlockedAt = undefined;
      }
    });
    this.chrome.runtime.onMessage.addListener((message, sender) => {
      if (message?.kind === "agent-interaction") void this.epochs.observe(message, sender).catch(() => {});
    });
    this.chrome.debugger.onEvent.addListener((source, method, params) => {
      if (method === "Page.downloadWillBegin") this.agent.noteClickDownload(source, params);
    });
    this.chrome.debugger.onDetach.addListener((source, reason) => {
      this.agent.sessionOver(source.tabId);
      for (const state of this.agent.active) {
        if (state.tabId !== source.tabId || state.plan.action === "release_tab") continue;
        state.attached = false;
        state.sessionEnded = true;
        if (!state.detaching) {
          // The person can end every debugger session from the bar Chrome shows.
          state.cancelCause ??= reason === "canceled_by_user" ? "debugging_ended_by_person" : "debugger_detached";
          state.cancelled = true;
          state.cancelWait?.();
          state.navigationGuard?.cancel();
        }
        state.frames?.close();
        void state.navigationGuard?.close().catch(() => {});
        state.navigationNetwork?.close();
        this.epochs.endAction(state.inputAction);
        this.agent.forgetFocus(state);
      }
    });
    console.info("Fonso group listeners registered: tabs.onUpdated, tabs.onMoved, tabGroups.onUpdated; status reconciliation enabled");
  }

  // Withdraws a recorded tab if Chrome no longer has it in a recorded group.
  recheck(tabId, source) {
    if (!this.tabs.tabs.has(tabId)) return;
    void this.tabs.recheck(tabId, source, group => {
      // Taking a tab out also uses the group, unless an agent returned the tab.
      if (!this.agent.isReturning(tabId)) this.tabs.touched(group);
    });
  }

  // Decide when Chrome first reports a tab opened from a group member whether
  // agent input caused it. Only then does the pop-up path run: it groups the
  // tab, gives it the opener's claim and restores focus. A tab the person
  // opens from a handed tab (a link click, middle click, "open in new tab")
  // gets none of that. If Chrome itself places it in an Agent group, it is
  // adopted there as an unclaimed handed tab like any other tab the person
  // drags in, and an agent must claim it with claim_tab.
  popupOwner(tabId, openerTabId) {
    if (this.popupSources.has(tabId)) return this.popupSources.get(tabId).owner;
    const owner = this.agent.inputRoute(openerTabId);
    if (!owner) this.tabs.adoptionDecision(tabId, "popup", "opened_without_agent_input");
    return owner;
  }

  notePopup(tabId, openerTabId, owner, windowId, activated = false) {
    if (this.popupSources.has(tabId)) {
      const popup = this.popupSources.get(tabId);
      popup.activated ||= activated;
      popup.windowId ??= windowId;
      return;
    }
    const previous = this.lastActivation?.tabId === tabId ? this.lastActivation : null;
    // The event about a navigation target names no window, and there may be no last focus yet.
    const focused = windowId !== undefined && this.lastFocus?.windowId === windowId ? this.lastFocus : null;
    const restoreWindow = previous?.previousWindow ?? (focused ? focused.previousWindow : this.focusedWindow);
    this.popupSources.set(tabId, {
      openerTabId, owner, windowId, activated: activated || !!previous,
      restoreWindow,
      restoreTab: previous?.previousTab ?? this.activeTabs.get(restoreWindow),
    });
  }

  async handleCreated(tabId) {
    await Promise.all([...this.tabs.creations]);
    if (this.tabs.extensionCreated.has(tabId)) { this.popupSources.delete(tabId); return; }
    await this.adoptPopup(tabId);
  }

  async adoptPopup(tabId) {
    if (this.popupTasks.has(tabId)) return this.popupTasks.get(tabId);
    const pending = this.doAdoptPopup(tabId).catch(() => {}).finally(() => {
      this.popupTasks.delete(tabId);
      this.popupSources.delete(tabId);
    });
    this.popupTasks.set(tabId, pending);
    return pending;
  }

  async doAdoptPopup(tabId) {
    const popup = this.popupSources.get(tabId);
    if (!popup || this.tabs.tabs.has(tabId)) return;
    // The opener, not a page-supplied URL, determines whether popup recovery is
    // allowed. Never group, activate, or restore anything for an outside opener.
    const opener = this.tabs.tabs.get(popup.openerTabId);
    await this.tabs.eligible(popup.openerTabId, opener);
    // The pop-up inherits the claim of the route whose input opened it, and
    // only while that route still holds the opener. A claim that changed
    // hands or ended since then is never copied.
    const ownerStillHoldsOpener = () => this.tabs.tabs.get(popup.openerTabId) === opener
      && this.agent.claims.get(popup.openerTabId) === popup.owner;
    if (!ownerStillHoldsOpener()) {
      this.tabs.adoptionDecision(tabId, "popup", "opener_claim_changed");
      return;
    }
    const record = await this.tabs.adoptPopup(tabId, popup.openerTabId);
    // Grouping and the observer install wait on Chrome, and the opener's
    // route can end meanwhile, releasing its claims. A pop-up of a
    // route that has ended stays an unclaimed agent-opened tab, and nothing
    // is focused for it.
    if (this.tabs.tabs.get(tabId) !== record) return;
    if (!ownerStillHoldsOpener()) {
      this.tabs.adoptionDecision(tabId, "popup", "opener_claim_changed");
      return;
    }
    this.agent.claim(tabId, popup.owner);
    await this.epochs.install(tabId);
    if (this.tabs.tabs.get(tabId) !== record) return;
    if (!ownerStillHoldsOpener()) {
      if (this.agent.claims.get(tabId) === popup.owner) this.agent.dropClaim(tabId);
      this.tabs.adoptionDecision(tabId, "popup", "opener_claim_changed");
      return;
    }
    if (popup.activated) {
      this.agent.popupFlags.add(popup.openerTabId);
      // This is the only foregrounding path. It restores remembered ids after
      // a script popup; it does not read the person's tab or window contents.
      if (popup.restoreTab !== undefined && popup.restoreWindow !== null) {
        await this.chrome.tabs.update(popup.restoreTab, { active: true });
        await this.chrome.windows.update(popup.restoreWindow, { focused: true });
      }
    }
  }
}
