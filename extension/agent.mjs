import { commandRefusal, debuggerError } from "./command-errors.mjs";
import { ServiceContract } from "./contract.mjs";
import { MARK_ACK_MS, observerUnavailable } from "./epochs.mjs";
import { bounded, DEADLINES, DETACH_MS, Refusal, releaseUnconfirmed } from "./errors.mjs";
import { classifyCommand, FRAME_RECTS_METHOD, HAS_FOCUS_METHOD, NATIVE_SELECT_METHOD, TYPE_CLEAR_STATE_METHOD, PREPARE_TYPE_CLEAR_METHOD, resolveParams, verifyRuntime } from "./commands.mjs";
import { CHOOSE_OPTION, LABELLED_CHOOSE_OPTION, LEGACY_CHOOSE_OPTION } from "./runtime-functions.mjs";
import { EDIT_TEXT_METHOD, prepareEditText, runEditText, validEditPlan } from "./edit-text.mjs";
import { Frames } from "./frames.mjs";
import { FrameGeometry } from "./frame-geometry.mjs";
import { retryExpiredScreenshot, screenshotFrameRects } from "./screenshot-frames.mjs";
import { diagnosticReason, probeReadDiagnostic } from "./read-diagnostics.mjs";
import { cssInputPoint, expectedInput, FOCUS_EMULATION, FRAME_INPUT_METHODS, frameConfirmsKey, frameConfirmsTabFocus, frameHasFocus, frameLineBreakTarget, frameRangeDownFocus, frameTypeClearState, frameWatchesKey, isCharInput, isMarkedInput, isNeutralEditorKey, isRangeDownKey, drawBeforeFocus, requirePaintedFrame } from "./input-frame.mjs";
import { attachFailureKind, attachRefusal, LEAVE_WITH_NAVIGATE } from "./attach-errors.mjs";
import { isErrorPage } from "./error-page.mjs";
import { settlePage, SettleTabReadFailure, watchNetwork } from "./settle.mjs";
import { isNavigationBlock, NavigationGuard, validateNavigationPolicy, webOrigin, withoutFragment } from "./navigation-guard.mjs";
import { navigationGuardBusy, PopupNavigationRules } from "./popup-navigation-rules.mjs";
import { EXTENSION_REVISION } from "./revision.mjs";
import { notInGroup } from "./tabs.mjs";

// How long a read waits for a discarded tab's page. It is part of the time
// cerebellum waits for the plan's attachment, so it stays well below that.
const DISCARDED_LOAD_MS = 2500;
// How long Chrome may take to begin a load from the tab's history. It took
// under 50 ms in Chrome 159.
const HISTORY_LOAD_MS = 250;
// How long a page may take to give way to about:blank, and how long a refused
// read waits for the page's counters. Both are normally done in milliseconds.
const LEAVE_MS = 5000;
const COUNTERS_MS = 1000;
const DETACH_RETRY_MS = 50;
// How long Chrome gets to end a session itself that it doesn't let us end, and
// how often we ask again after that (see letGoOfTab).
const SELF_END_MS = 500;
const LINGER_MS = [1000, 30000];
const BLANK = "about:blank";
const routeKey = route => `${route.channel}:${route.epoch}`;
const closed = (value, fields) => value && typeof value === "object" && !Array.isArray(value) && Object.keys(value).every(key => fields.includes(key));

// How long an attachment with emulated focus waits for the next plan of its
// call, and how long the plans of one call may keep it. Cerebellum ends it
// itself; these only bound a call that stopped without saying so.
const FOCUS_HOLD_IDLE_MS = 2000;
const FOCUS_HOLD_TOTAL_MS = 20000;
const focusLost = () => new Refusal("fresh_read_required", "The page lost the focus it was given for this action, so nothing more was sent. Take a new snapshot, then try again.");

// The release a press or key-down owes, keyed by the button or key it holds,
// or null for any other command.
function releaseOwed({ method, params }) {
  if (method === "Input.dispatchMouseEvent" && params?.type === "mousePressed") {
    return { key: `mouse:${params.button}`, release: { method, params: { ...params, type: "mouseReleased" } } };
  }
  if (method === "Input.dispatchKeyEvent" && (params?.type === "keyDown" || params?.type === "rawKeyDown")) {
    // A key-up types nothing, so it carries the key's identity only.
    const { text: _text, unmodifiedText: _unmodifiedText, autoRepeat: _autoRepeat, commands: _commands, ...identity } = params;
    return { key: heldKey(params), release: { method, params: { ...identity, type: "keyUp" } } };
  }
  return null;
}

// The button or key whose release this command is, or null.
function releaseDischarged({ method, params }) {
  if (method === "Input.dispatchMouseEvent" && params?.type === "mouseReleased") return `mouse:${params.button}`;
  if (method === "Input.dispatchKeyEvent" && params?.type === "keyUp") return heldKey(params);
  return null;
}

const heldKey = params => `key:${params.code ?? params.key ?? params.windowsVirtualKeyCode}`;

function matchingKeyRelease(down, up) {
  return down?.method === "Input.dispatchKeyEvent" && ["keyDown", "rawKeyDown"].includes(down.params?.type)
    && up?.method === "Input.dispatchKeyEvent" && up.params?.type === "keyUp"
    && heldKey(down.params) === heldKey(up.params)
    && ["frame_id", "loader_id", "session_id"].every(key => down[key] === up[key]);
}

function isFocusTraversalPair(down, up) {
  if (!matchingKeyRelease(down, up) || down.params.type !== "keyDown") return false;
  // Only the two press_key Tab encodings qualify, not other Tab chords.
  const modifiers = down.params.modifiers;
  if (modifiers !== undefined && modifiers !== 8) return false;
  const fields = ["type", "key", "code", "windowsVirtualKeyCode", ...(modifiers === 8 ? ["modifiers"] : [])];
  const isTab = params => params.key === "Tab" && params.code === "Tab"
    && params.windowsVirtualKeyCode === 9 && params.modifiers === modifiers;
  return closed(down.params, [...fields, "focusBackendNodeId"]) && closed(up.params, fields)
    && isTab(down.params) && isTab(up.params);
}

export function validatePlan(plan, boundNativeSelect = true, pressGuard = true, editText = true) {
  if (!closed(plan, ["version", "action", "tab", "url", "opener_tab", "interaction_epoch", "observer_continuity", "commands", "navigation_guard", "focus_hold", "leave_extension_frame"]) || plan.version !== 2) throw new Refusal("invalid_plan");
  const fields = {
    status: ["version", "action"], close: ["version", "action"],
    open_tab: ["version", "action", "url", "opener_tab"], claim_tab: ["version", "action", "tab"],
    release_tab: ["version", "action", "tab"], release_focus: ["version", "action", "tab"],
    present: ["version", "action", "tab"],
    cdp: ["version", "action", "tab", "interaction_epoch", "observer_continuity", "commands", "navigation_guard", "focus_hold", "leave_extension_frame"],
  }[plan.action];
  if (!fields || !closed(plan, fields)) throw new Refusal("invalid_plan");
  if (["claim_tab", "present", "release_focus", "cdp"].includes(plan.action) && typeof plan.tab !== "string") throw new Refusal("invalid_plan");
  if (plan.action === "release_tab" && (typeof plan.tab !== "string" || !plan.tab)) throw new Refusal("invalid_plan");
  if ("url" in plan && typeof plan.url !== "string" || "opener_tab" in plan && typeof plan.opener_tab !== "string") throw new Refusal("invalid_plan");
  if (plan.action === "cdp") {
    if ("focus_hold" in plan && !["begin", "keep", "end"].includes(plan.focus_hold)) throw new Refusal("invalid_plan");
    if (!Array.isArray(plan.commands) || !plan.commands.length || plan.commands.length > 256) throw new Refusal("invalid_plan");
    for (const [index, command] of plan.commands.entries()) {
      // Chrome can expose an empty loader before a document commits. Preserve
      // top-level reads; frame resolution still rejects such a scope for input.
      if (!closed(command, ["method", "params", "frame_id", "session_id", "loader_id"]) || ["frame_id", "session_id", "loader_id"].some(key => key in command && (typeof command[key] !== "string" || !command[key] && key !== "loader_id")) || ["frame_id", "session_id", "loader_id"].some(key => key in command) && !["frame_id", "session_id", "loader_id"].every(key => key in command)) throw new Refusal("invalid_plan");
      if (classifyCommand(command, boundNativeSelect, pressGuard, editText) === "input" && command.method === EDIT_TEXT_METHOD
          && !validEditPlan(plan, FOCUS_EMULATION)) throw new Refusal("invalid_command");
      const { method, params } = command;
      if (params.clickTarget?.approvedBackendNodeId !== undefined) {
        const release = plan.commands[index + 1];
        if (release?.method !== method || release.params?.type !== "mouseReleased"
            || !["x", "y", "button", "clickCount"].every(key => release.params[key] === params[key])
            || !["frame_id", "loader_id", "session_id"].every(key => release[key] === command[key])) throw new Refusal("invalid_command");
      }
      if (method === PREPARE_TYPE_CLEAR_METHOD && !plan.navigation_guard) throw new Refusal("invalid_command");
      const keyEvent = method === "Input.dispatchKeyEvent";
      const keyUp = keyEvent && params.type === "keyUp";
      const char = isCharInput(command);
      const keyboard = method === "Input.insertText" || keyEvent && !keyUp;
      if ("focusBackendNodeId" in params || (plan.navigation_guard && keyboard)) {
        if (!plan.navigation_guard || !keyboard || !command.frame_id || !command.loader_id || !command.session_id
            || !Number.isSafeInteger(params.focusBackendNodeId) || params.focusBackendNodeId <= 0) throw new Refusal("invalid_command");
      }
      if (plan.navigation_guard && char) {
        const code = typeof params.text === "string" && params.text.codePointAt(0);
        if (!code || code < 32 || code >= 0xD800 && code <= 0xDFFF || [...params.text].length !== 1
            || !closed(params, ["type", "text", "focusBackendNodeId", "clearKind"])) throw new Refusal("invalid_command");
      }
      if ("clearKind" in params && (!plan.navigation_guard || !Number.isSafeInteger(params.focusBackendNodeId)
          || !(char || keyEvent && isNeutralEditorKey(params))
          || !["field", "editable", ".CodeMirror", ".cm-editor", ".monaco-editor", ".ace_editor"].includes(params.clearKind))) throw new Refusal("invalid_command");
      if (keyEvent && "commands" in params) {
        const release = plan.commands[index + 1];
        if (!plan.navigation_guard || !isNeutralEditorKey(params)
            || !closed(params, ["type", "key", "commands", "focusBackendNodeId", "clearKind"])
            || !matchingKeyRelease(command, release) || release.params.key !== "Unidentified"
            || !closed(release.params, ["type", "key"])) throw new Refusal("invalid_command");
      }
      if (plan.navigation_guard && keyEvent && !char && !(keyUp
        ? matchingKeyRelease(plan.commands[index - 1], command)
        : matchingKeyRelease(command, plan.commands[index + 1]))) throw new Refusal("invalid_command");
    }
    if ("navigation_guard" in plan) validateNavigationPolicy(plan.navigation_guard);
    // Leaving a page loses it, so only a guarded navigation that names the
    // state it was decided on may do that.
    if ("leave_extension_frame" in plan && (plan.leave_extension_frame !== true || !plan.navigation_guard || "focus_hold" in plan
        || plan.commands.length !== 1 || plan.commands[0].method !== "Page.navigate" || "frame_id" in plan.commands[0]
        || !Number.isSafeInteger(plan.interaction_epoch) || !Number.isSafeInteger(plan.observer_continuity))) throw new Refusal("invalid_plan");
  }
  return plan;
}

export class Agent {
  constructor(chrome, tabs, epochs, peers) {
    this.chrome = chrome;
    this.tabs = tabs;
    this.epochs = epochs;
    this.peers = peers;
    this.claims = new Map();
    this.baselines = new Map();
    this.blankNavigations = new Map();
    // Tabs this extension has just emptied to get rid of another extension's
    // frame (see leavePage). Kept in memory only, so a restart ends it.
    this.emptied = new Map();
    this.active = new Set();
    this.connectionEpoch = null;
    this.contract = null;
    this.navigation = new Map();
    // Each route's most recently used tab, so a tab it opens lands beside it.
    this.lastUsed = new Map();
    this.groupInventory = new Map();
    // Opened tabs this extension is taking out of their group right now.
    this.returning = new Set();
    this.popupNavigationRules = new PopupNavigationRules(chrome, undefined, members => this.observeGroupMembers(members));
    this.popupFlags = new Set();
    this.pendingAttaches = new Set();
    this.focusHolds = new Map();
    // Tabs where a session of ours is over for us, but not yet for Chrome.
    this.lingering = new Map();
  }

  connect(epoch, contract = new ServiceContract()) {
    this.connectionEpoch = epoch;
    this.contract = contract;
    for (const state of this.active) state.cancelWait?.();
    this.clearClaims();
    this.lastUsed.clear();
    this.blankNavigations.clear();
    probeReadDiagnostic("baseline_cleared", { reason: "connected", baselineCount: this.baselines.size });
    this.baselines.clear();
  }

  async disconnect() {
    this.connectionEpoch = null;
    const active = [...this.active];
    for (const state of active) {
      state.cancelled = true;
      if (state.plan.action === "release_tab") this.active.delete(state);
    }
    await Promise.all(active.map(state => this.detach(state)));
    // A dropped native port ends claims, not handovers. Handed tabs stay in
    // their recorded Agent group with their handles, so a reconnect lists them
    // as unclaimed and an agent re-claims. Only the person gives tabs back
    // (drag-out, close, toolbar toggle), or a tab that is no longer in any
    // recorded group is withdrawn on its next membership check.
    this.clearClaims();
    this.blankNavigations.clear();
    probeReadDiagnostic("baseline_cleared", { reason: "disconnected", baselineCount: this.baselines.size });
    this.baselines.clear();
  }

  claim(tabId, owner) {
    if (this.claims.get(tabId) === owner) return;
    this.emptied.delete(tabId);
    this.claims.set(tabId, owner);
    this.tabs.custodyChanged();
  }

  noteUse(route, tabId, record) {
    this.lastUsed.set(route, tabId);
    this.tabs.used(this.tabs.groups.get(record.groupId));
  }

  dropClaim(tabId) {
    this.emptied.delete(tabId);
    if (this.claims.delete(tabId)) this.tabs.custodyChanged();
  }

  clearClaims() {
    if (this.claims.size) this.tabs.custodyChanged();
    this.emptied.clear();
    this.claims.clear();
  }

  withdraw(tabId, record) {
    this.blankNavigations.delete(tabId);
    this.dropClaim(tabId);
    probeReadDiagnostic("baseline_cleared", { tabId, reason: "withdrawn", baselinePresent: this.baselines.has(tabId) });
    this.baselines.delete(tabId);
    this.navigation.delete(tabId);
    this.popupFlags.delete(tabId);
    this.epochs.forget(tabId);
    for (const state of this.active) if (state.tabId === tabId) {
      // The ungroup can trigger withdrawal before Chrome acknowledges it.
      // Only that record's release gets to continue to the confirmation read.
      if (record && state.pendingRelease?.record === record) continue;
      state.cancelCause ??= "tab_left_group";
      state.cancelled = true;
      void this.detach(state).catch(() => {});
    }
    void this.epochs.disable(tabId);
  }

  // Chrome gave the tab a new id (see AgentTabs.replace). What belonged to its
  // old page ends as on a withdrawal; only the claim moves on.
  replace(addedId, removedId, record) {
    const owner = this.claims.get(removedId);
    this.epochs.replace(addedId, removedId);
    this.noteStop(removedId, "tab_replaced");
    this.withdraw(removedId, record);
    this.baselines.delete(addedId);
    if (owner !== undefined) this.claim(addedId, owner);
    for (const [route, tabId] of this.lastUsed) if (tabId === removedId) this.lastUsed.set(route, addedId);
  }

  // The id and record of a tab whose record was read earlier. Chrome can give
  // the tab a new id meanwhile, and the handle then still names it.
  current(tabId, record) {
    if (!record || this.tabs.tabs.get(tabId) === record) return [tabId, record];
    return [...this.tabs.tabs].find(([, { handle }]) => handle === record.handle) ?? [tabId, record];
  }

  async release(key) {
    // A close can release claims while another call on the route is attached.
    // Cancel and detach that work before rotating handles or returning tabs.
    const active = [...this.active].filter(state => state.route === key && state.tabId !== undefined);
    for (const state of active) {
      state.cancelCause ??= "tabs_released";
      state.cancelled = true;
    }
    await Promise.all(active.map(state => this.detach(state)));
    const records = [...this.claims.keys()].map(tabId => [tabId, this.tabs.tabs.get(tabId)]);
    for (const [listedId, listed] of records) {
      const [tabId, record] = this.current(listedId, listed);
      if (this.claims.get(tabId) !== key || this.tabs.tabs.get(tabId) !== record) continue;
      this.dropClaim(tabId);
      this.blankNavigations.delete(tabId);
      probeReadDiagnostic("baseline_cleared", { tabId, reason: "released", baselinePresent: this.baselines.has(tabId) });
      this.baselines.delete(tabId);
      if (!record) continue;
      if (record.kind === "handed") {
        this.tabs.withdraw(tabId, record);
        // Only a still-eligible handed tab is ungrouped. An externally withdrawn
        // tab is already the person's tab and must not be driven during cleanup.
        const tab = await this.chrome.tabs.get(tabId).catch(() => null);
        if (!this.tabs.tabs.has(tabId) && this.tabs.groups.of(tab)) await this.chrome.tabs.ungroup(tabId);
      } else await this.returnOpened(tabId, record);
    }
    await this.tabs.save();
  }

  async goodbye(route) {
    const key = routeKey(route);
    for (const state of this.active) if (state.route === key) state.cancelled = true;
    await Promise.all([...this.active].filter(state => state.route === key).map(state => this.detach(state)));
    // A route close ends that route's claims, not the person's handovers.
    // Handed tabs stay in their recorded Agent group with their handles, so a
    // reconnecting route lists them as unclaimed and claims them again.
    // Tabs the agent opened leave the group, as they do on the close action:
    // no other route could use them, and a tab the person closes while it is
    // still grouped leaves a saved group behind in Chrome's bookmarks bar.
    const records = [...this.claims.keys()].map(tabId => [tabId, this.tabs.tabs.get(tabId)]);
    for (const [listedId, listed] of records) {
      const [tabId, record] = this.current(listedId, listed);
      if (this.claims.get(tabId) !== key || this.tabs.tabs.get(tabId) !== record) continue;
      this.dropClaim(tabId);
      this.blankNavigations.delete(tabId);
      probeReadDiagnostic("baseline_cleared", { tabId, reason: "released", baselinePresent: this.baselines.has(tabId) });
      this.baselines.delete(tabId);
      if (record && record.kind !== "handed") await this.returnOpened(tabId, record);
    }
    this.lastUsed.delete(key);
    await this.tabs.save();
  }

  // Takes a released agent-opened tab out of its group and out of custody. It
  // stays recorded until Chrome confirms: a tab that is in a recorded group
  // without a record would be adopted as one the person handed over. If Chrome
  // refuses, the tab stays as an unclaimed opened tab that no route can use.
  async returnOpened(tabId, record) {
    this.returning.add(tabId);
    try {
      const replaced = () => {
        const [id, moved] = this.current(tabId, record);
        return id !== tabId && this.returnOpened(id, moved);
      };
      try { await this.tabs.eligible(tabId, record); } catch { return await replaced(); } // Else it has left already.
      try { await this.chrome.tabs.ungroup(tabId); }
      catch { return await (replaced() || this.rotateHandle(tabId, record)); }
      this.tabs.withdraw(tabId, record);
    } finally { this.returning.delete(tabId); }
  }

  // Whether this extension, not the person, is taking the tab out of its group.
  isReturning(tabId) {
    return this.returning.has(tabId) || [...this.active].some(state => state.tabId === tabId && state.pendingRelease);
  }

  // Gives a released agent-opened tab a new handle, so the old one no longer
  // names it. If no new handle can be recorded, the tab leaves custody
  // instead, which also makes the old handle unknown.
  async rotateHandle(tabId, record) {
    try {
      const handle = await this.tabs.mintHandle();
      if (this.tabs.tabs.get(tabId) === record) record.handle = handle;
    } catch { this.tabs.withdraw(tabId, record); }
  }

  // The route whose CDP plan has dispatched input to tabId and is still
  // attached there while that route holds the claim, or null. Only such a
  // plan can have caused a pop-up from tabId; a tab opened while no agent
  // input is in flight is the person's own action.
  inputRoute(tabId) {
    for (const state of this.active) {
      // The offline demo's document scope cannot authorize a second tab.
      if (!state.checkDocument && state.tabId === tabId && state.input && !state.popupAttributionEnded && state.attached && this.claims.get(tabId) === state.route) return state.route;
    }
    return null;
  }

  clickObservation(tabId) {
    for (const state of this.active) {
      if (state.tabId === tabId && state.clickObservation && state.attached && !state.cancelled && state.epoch === this.connectionEpoch && this.claims.get(tabId) === state.route) return state.clickObservation;
    }
    return null;
  }

  noteClickNavigation(info) {
    const click = this.clickObservation(info.tabId);
    if (!click || click.webFrame !== info.frameId || click.navigationUrl || !info.url) return false;
    click.navigationUrl = info.url;
    return true;
  }

  noteClickDownload(source, params) {
    const click = this.clickObservation(source.tabId);
    if (!click || click.session !== source.sessionId || click.frame !== params.frameId || click.download || !params.url) return;
    click.download = { url: params.url };
    click.wake?.();
  }

  noteClickCommit(info) {
    const click = this.clickObservation(info.tabId);
    if (!click || click.webFrame !== info.frameId) return;
    click.committed = true;
    click.wake?.();
  }

  settleClickNavigation(state, completed) {
    const click = state.clickObservation;
    delete state.clickObservation;
    if (!click) return;
    const matchesNavigation = click.navigationUrl && click.navigationUrl === click.download?.url;
    state.downloadObservation = !completed ? "input_unconfirmed" : click.committed ? "document_committed"
      : matchesNavigation ? "matched_navigation" : click.navigationUrl ? "navigation_without_match"
        : click.download ? "event_only" : "no_signal";
    if (!completed || click.committed || (click.navigationUrl && !matchesNavigation)) {
      if (click.navigationUrl && this.tabs.tabs.get(state.tabId) === state.tabRecord) this.epochs.bump(state.tabId, click.webFrame);
      return;
    }
    // A Chrome download event on the released button's session and frame
    // is positive evidence even when Chrome sent no navigation notification.
    if (!click.download) return;
    // A server-selected basename can contain secrets that have no DOM field
    // metadata to mask them. Do not send it to the native adapter.
    state.download = click.download;
  }

  async waitForClickDownload(state) {
    const click = state.clickObservation;
    if (!click?.navigationUrl || click.committed || click.download) return;
    let timer;
    try {
      await new Promise(resolve => {
        // An attachment response can arrive after the mouse acknowledgement.
        // An ordinary commit or a download event ends this bounded wait early.
        click.wake = state.cancelWait = resolve;
        timer = setTimeout(resolve, 750);
      });
    } finally {
      clearTimeout(timer);
      delete click.wake;
      delete state.cancelWait;
    }
  }

  async observeClickRelease(state, target, scope) {
    // These are extension-owned commands, not part of the caller vocabulary.
    // Page.enable gates Page.downloadWillBegin on the exact debugger session.
    state.downloadObservation = "not_enabled";
    try {
      const frame = scope?.frame.frame_id ?? (await bounded(this.chrome.debugger.sendCommand(target, "Page.getFrameTree", {}), "reply")).frameTree?.frame?.id;
      const webFrame = scope ? scope.frame.web_navigation_frame_id : 0;
      if (!frame || !Number.isSafeInteger(webFrame)) return null;
      await bounded(this.chrome.debugger.sendCommand(target, "Page.enable", {}), "reply");
      return { frame, webFrame, session: target.sessionId };
    } catch { return null; } // Without positive download evidence, count navigation normally.
  }

  alive(state) {
    if (state.cancelled || this.connectionEpoch !== state.epoch) throw this.stopped(state);
  }

  // `cancelled` alone doesn't say what ended the action, and several unrelated
  // events do. cerebellum words the recorded cause for the agent.
  stopped(state) {
    return new Refusal("cancelled", undefined, state.cancelCause ? { cancel_cause: state.cancelCause } : {});
  }

  // Chrome reports the loss of a tab in several events, in no fixed order. An
  // event that names what happened to the tab replaces an earlier, vaguer cause.
  noteStop(tabId, cause) {
    for (const state of this.active) if (state.tabId === tabId) state.cancelCause = cause;
  }

  releaseTarget(state) {
    const { tabId, tabRecord } = state;
    if (this.tabs.tabs.get(tabId) !== tabRecord || tabRecord.handle !== state.plan.tab) throw notInGroup();
    const owner = this.claims.get(tabId);
    if (owner && owner !== state.route) throw new Refusal("tab_claimed_by_other_route");
    if (owner !== state.route) throw new Refusal("tab_not_claimed");
    if (tabRecord.kind !== "handed") throw new Refusal("tab_not_handed");
    this.alive(state);
  }

  guardReleasedTab(state) {
    this.alive(state);
    if (this.tabs.tabs.has(state.tabId)) throw releaseUnconfirmed();
  }

  async releaseTab(state) {
    this.alive(state);
    const { tabId, tabRecord } = state;
    const member = await this.tabs.eligible(tabId, tabRecord);
    const group = this.tabs.groups.of(member);
    if (!group) throw notInGroup();
    this.releaseTarget(state);

    let settle;
    const settled = new Promise(resolve => { settle = resolve; });
    state.pendingRelease = { record: tabRecord, settled };
    try {
      let acknowledged = false;
      try {
        await this.chrome.tabs.ungroup(tabId);
        acknowledged = true;
      } catch { /* The rejection alone does not establish whether the tab left. */ }
      const tab = await this.chrome.tabs.get(tabId).catch(() => null);
      // After a disconnect, let status on the new epoch reconcile custody.
      // The old action must not withdraw a tab that another route can reclaim.
      if (this.connectionEpoch !== state.epoch) this.alive(state);
      const current = this.tabs.tabs.get(tabId);
      if (current && (current !== tabRecord || current.handle !== state.plan.tab)) throw releaseUnconfirmed();

      // A tab the person meanwhile dragged to another Agent group is still
      // handed over, so that isn't a return either.
      const stillMember = tab?.groupId === group.id || !!this.tabs.groups.of(tab);
      if (!acknowledged && current && this.tabs.groups.keeps(group) && stillMember) {
        this.alive(state);
        throw new Refusal("tab_release_refused");
      }
      const outside = tab && Number.isInteger(tab.groupId) && Number.isInteger(tab.windowId) && !stillMember;
      if (!tab || outside) {
        try { await (this.tabs.withdraw(tabId, tabRecord) ?? this.tabs.save()); }
        catch { throw releaseUnconfirmed(); }
      }
      this.alive(state);
      if (!acknowledged || !outside) throw releaseUnconfirmed();
      this.guardReleasedTab(state);
      return { tab: state.plan.tab, connection_epoch: state.epoch };
    } finally {
      delete state.pendingRelease;
      settle();
    }
  }

  async guard(state) {
    this.alive(state);
    let tab;
    if (state.tabId !== undefined) {
      tab = await this.tabs.eligible(state.tabId, state.tabRecord);
      if (state.tabRecord && (this.tabs.tabs.get(state.tabId) !== state.tabRecord || state.plan.tab && state.tabRecord.handle !== state.plan.tab)) throw notInGroup();
      if (this.claims.get(state.tabId) !== state.route) throw new Refusal("tab_not_claimed");
      if (state.checkDocument) await state.checkDocument(tab);
    }
    this.alive(state);
    return tab;
  }

  // A tab that Chrome discarded has no page until it is loaded again, and
  // Chrome does that on its own only when the person opens the tab. A read
  // loads it in the background. Input needs an earlier read of the same page,
  // so it never does; that read can't have happened.
  //
  // The page comes from the tab's history, as when the person opens the tab,
  // so it may be the copy in Chrome's cache. tabs.reload would ask before it
  // sends a form again, and Chrome brings the tab forward for that question.
  // It is only used where the history can't load the page. With its
  // WebContentsDiscard feature, Chrome 159 keeps an empty frame in a discarded
  // tab. Asked to load such a tab from its history, it loads nothing, and the
  // tab then stays empty even after it comes forward, so don't ask.
  async loadDiscarded(state, tab) {
    if (!tab?.discarded || state.plan.interaction_epoch !== undefined) return;
    const until = performance.now() + DISCARDED_LOAD_MS;
    const poll = async (waiting, end) => {
      do {
        await new Promise(resolve => setTimeout(resolve, 25));
        tab = await this.guard(state);
      } while (waiting() && performance.now() < end);
    };
    const ask = answer => bounded(answer, "attach", DISCARDED_LOAD_MS / 3);
    const send = (method, params) => ask(this.chrome.debugger.sendCommand({ tabId: state.tabId }, method, params));
    const frames = await ask(this.chrome.webNavigation.getAllFrames({ tabId: state.tabId })).catch(() => null);
    const history = frames?.length === 0 && await send("Page.getNavigationHistory", {}).catch(() => null);
    const entry = history && history.entries?.[history.currentIndex];
    // The person may have opened the tab meanwhile, which loads it too.
    tab = await this.guard(state);
    if (tab.discarded && entry && entry.url === tab.url) {
      await send("Page.navigateToHistoryEntry", { entryId: entry.id }).catch(() => {});
      await poll(() => tab.discarded, performance.now() + HISTORY_LOAD_MS);
    }
    if (tab.discarded) await bounded(this.chrome.tabs.reload(state.tabId), "attach", Math.max(1, until - performance.now()));
    // A page still loading at the end is read as it is, like any other.
    if (tab.discarded || tab.status !== "complete") await poll(() => tab.discarded || tab.status !== "complete", until);
  }

  async prepare(route, command, epoch, checkDocument) {
    const boundNativeSelect = this.contract.has(43);
    const revision45 = this.contract.has(45);
    const revision46 = this.contract.has(46);
    const plan = validatePlan(command, boundNativeSelect, revision45, revision46);
    for (const item of plan.commands ?? []) await verifyRuntime(item);
    const state = { plan, boundNativeSelect, revision45, revision46, route: routeKey(route), epoch, checkDocument, cancelled: false, input: false, attached: false };
    this.active.add(state);
    try {
      this.alive(state);
      if (plan.action === "release_tab") {
        const { tabId, record } = await this.tabs.resolve(plan.tab);
        state.tabId = tabId;
        state.tabRecord = record;
        this.releaseTarget(state);
        await this.endFocus(tabId);
      } else if (plan.action === "cdp") {
        const { tabId, record } = await this.tabs.resolve(plan.tab);
        state.tabId = tabId;
        state.tabRecord = record;
        await this.guard(state);
        if (["keep", "end"].includes(plan.focus_hold)) {
          this.adoptFocus(state);
          return state;
        }
        await this.endFocus(tabId);
        if (this.pendingAttaches.size) throw new Refusal("debugger_busy", "Chrome is still disconnecting from the previous call. Wait a few seconds, then take a snapshot.");
        try { await this.connectDebugger(state); }
        catch (error) {
          if (!plan.leave_extension_frame || error.detail?.attach_reason !== "extension_frame") throw error;
          // Leaving the page is the plan's own work, so it waits for dispatch.
          state.extensionFrame = error;
          return state;
        }
        await this.loadDiscarded(state, await this.guard(state));
      }
      return state;
    } catch (error) {
      state.cancelled = true;
      if (plan.focus_hold && state.tabId !== undefined) await this.endFocus(state.tabId);
      try { await this.detach(state); } catch { /* Cleanup is unconfirmed; retain the state for disconnect cleanup. */ }
      this.noteAttachment(state, error);
      if (error.detached) this.active.delete(state);
      throw error;
    }
  }

  // Whether a failed plan has left the tab without our debugger.
  noteAttachment(state, error) {
    error.detached = state.attachSettled !== false && !state.attached;
    // Chrome may still answer. The plan is cancelled, so an attachment that
    // comes now is given back at once; this says whether that worked.
    if (state.attachSettled === false) error.attaching = state.attaching;
  }

  async connectDebugger(state) {
    state.attachSettled = false;
    // Attach is not dispatch: none of the plan's commands run here.
    // A late attach completion still detaches even after timeout/cancellation.
    probeReadDiagnostic("debugger_timing", { tabId: state.tabId, phase: "attach_start" });
    const pending = this.attach(state).then(async () => {
      probeReadDiagnostic("debugger_timing", { tabId: state.tabId, phase: "attach_done" });
      const held = this.focusHolds.get(state.tabId);
      if (held?.cancelled) await this.finishDetach(held);
      state.attached = true;
      if (this.tabs.tabs.get(state.tabId) === state.tabRecord) state.inputAction = this.epochs.beginAction(state.tabId);
      if (state.cancelled || this.connectionEpoch !== state.epoch) {
        await this.detach(state);
        if (!state.attached) this.active.delete(state);
      }
    }).finally(() => {
      state.attachSettled = true;
      this.pendingAttaches.delete(pending);
      if (state.cancelled && !state.attached) this.active.delete(state);
    });
    this.pendingAttaches.add(pending);
    state.attaching = pending.then(() => !state.attached, () => !state.attached);
    try { await bounded(pending, "attach"); } catch (error) {
      if (error instanceof Refusal && error.reason !== "attach_deadline") throw error;
      throw attachRefusal(error);
    }
  }

  // Another extension's frame keeps the debugger out of the whole tab. Leaving
  // the page removes that frame, and about:blank loads nothing. The page and
  // what is typed into it are lost, so this is only for a plan that replaces the
  // page anyway, after the checks that the replacement itself needs.
  async leavePage(state) {
    const { tabId, tabRecord, route, plan, extensionFrame } = state;
    await this.checkNavigationBaseline(state);
    const tab = await this.guard(state);
    const { url } = plan.commands[0].params;
    if (url.includes("#") && (!tab.url || withoutFragment(new URL(url).href) === withoutFragment(tab.url))) {
      // Chrome would only scroll to a part of the open page and keep its text.
      const { remedy } = extensionFrame.detail;
      extensionFrame.detail.remedy = `${remedy} An address that only adds a # part doesn't load the page again, so leave that part out.`;
      throw extensionFrame;
    }
    const record = this.epochs.record(tabId);
    const untouched = () => {
      this.alive(state);
      if (this.tabs.tabs.get(tabId) !== tabRecord || this.claims.get(tabId) !== route) throw notInGroup();
      if (record.epoch !== plan.interaction_epoch) throw this.epochs.moved(tabId);
    };
    untouched();
    if (record.continuity !== plan.observer_continuity) throw observerUnavailable();
    // Registered before the page goes, so that an event which ends this
    // exception can't come too early to be seen.
    const emptied = { route, record: tabRecord };
    this.emptied.set(tabId, emptied);
    const leaving = { state, frameId: 0, started: false, url: BLANK, deadline: Date.now() + LEAVE_MS };
    this.navigation.set(tabId, leaving);
    const until = performance.now() + LEAVE_MS;
    try {
      try { await bounded(this.chrome.tabs.update(tabId, { url: BLANK }), "attach", LEAVE_MS); }
      catch (error) { throw error.reason ? error : extensionFrame; }
      for (;;) {
        await this.guard(state);
        const frames = await bounded(this.chrome.webNavigation.getAllFrames({ tabId }), "attach").catch(() => null);
        const top = frames?.find(frame => frame.frameId === 0);
        // Even a person who comes in now finds the page left already.
        if (top?.url === BLANK && top.documentId) { emptied.documentId = top.documentId; break; }
        untouched();
        if (performance.now() >= until) throw new Refusal("attach_deadline");
        await new Promise(resolve => setTimeout(resolve, 25));
      }
    } catch (error) {
      if (this.emptied.get(tabId) === emptied) this.emptied.delete(tabId);
      if (this.navigation.get(tabId) === leaving) this.navigation.delete(tabId);
      if (error.reason !== "attach_deadline") throw error;
      throw new Refusal("debugger_busy", "Another extension has a frame open in this page, and the page didn't close in time. Chrome may be asking in the tab whether to leave it. Ask the person to look at the tab, then take a snapshot.", { attach_failure: "rejection", attach_reason: "extension_frame" });
    }
    state.pageLeft = true;
    // Nothing of the page that the plan's counters describe is left. From here
    // on the plan is one that leaves a blank tab without an observer.
    const { interaction_epoch: _epoch, observer_continuity: _continuity, ...blankPlan } = plan;
    state.plan = blankPlan;
    try { await this.connectDebugger(state); }
    catch (error) {
      if (error.detail) error.detail.remedy = "The debugger couldn't connect to this tab, even without the other extension's frame.";
      throw error;
    }
    await this.guard(state);
  }

  // Whether the tab still shows the blank page that leavePage put there for
  // this claim. It may be left without an observer, but only by a guarded
  // navigation.
  async showsEmptied(state) {
    const emptied = this.emptied.get(state.tabId);
    if (!emptied?.documentId || !state.plan.navigation_guard || emptied.route !== state.route || emptied.record !== state.tabRecord) return false;
    const frames = await bounded(this.chrome.webNavigation.getAllFrames({ tabId: state.tabId }), "reply");
    return this.emptied.get(state.tabId) === emptied && frames?.find(frame => frame.frameId === 0)?.documentId === emptied.documentId;
  }

  // Chrome ends focus emulation with the attachment. A background page then
  // loses focus and gets it again with the next plan, and many pages reload
  // their data each time. The plans of one click or typing call therefore
  // share an attachment: "begin" starts it, "keep" continues it and "end" is
  // its last plan. Everything else a plan set up is still undone after it.
  keepsFocus(state) {
    return ["begin", "keep"].includes(state.plan.focus_hold) && state.completed && state.attached && !state.cancelled
      && !state.held?.size && this.connectionEpoch === state.epoch && this.claims.get(state.tabId) === state.route
      && this.tabs.tabs.get(state.tabId) === state.tabRecord;
  }

  async parkFocus(state) {
    state.navigationNetwork?.close();
    // A page opened between two plans is not this plan's popup.
    state.popupAttributionEnded = true;
    try {
      await state.navigationGuard?.finish();
      await state.navigationGuard?.close();
    } catch { return this.detach(state); }
    this.epochs.endAction(state.inputAction);
    const left = (state.focusHeldSince ??= performance.now()) + FOCUS_HOLD_TOTAL_MS - performance.now();
    if (!this.keepsFocus(state) || left <= 0) return this.detach(state);
    // The state stays in `active`, so everything that stops a running plan on
    // this tab also ends the hold.
    this.focusHolds.set(state.tabId, state);
    state.focusTimer = setTimeout(() => { void this.endFocus(state.tabId); }, Math.min(FOCUS_HOLD_IDLE_MS, left));
  }

  adoptFocus(state) {
    const held = this.focusHolds.get(state.tabId);
    if (!held || held.cancelled || !held.attached || held.detaching || held.epoch !== state.epoch
        || held.route !== state.route || held.tabRecord !== state.tabRecord) throw focusLost();
    this.forgetFocus(held);
    held.attached = false;
    state.attached = true;
    state.focusHeldSince = held.focusHeldSince;
    state.frames = held.frames;
    state.frames?.continueWith(() => this.guard(state));
    state.inputAction = this.epochs.beginAction(state.tabId);
  }

  forgetFocus(held) {
    clearTimeout(held.focusTimer);
    if (this.focusHolds.get(held.tabId) !== held) return;
    this.focusHolds.delete(held.tabId);
    this.active.delete(held);
  }

  async endFocus(tabId) {
    const held = this.focusHolds.get(tabId);
    if (!held) return;
    held.cancelled = true;
    clearTimeout(held.focusTimer);
    // Nothing of the plan still runs, but a refused or unanswered detach
    // does not prove that Chrome stopped emulating focus.
    try { await bounded(held.focusDetach ?? this.detach(held), "cancel"); }
    catch { if (this.focusHolds.get(tabId) === held) this.endLater(tabId); }
  }

  async attach(state) {
    const target = { tabId: state.tabId };
    try {
      await this.chrome.debugger.attach(target, "1.3");
      return;
    } catch (error) {
      if (attachFailureKind(error) !== "another_debugger") throw await this.attachRejection(state, error);
      // detach only affects this extension's session, but it must never take
      // an attachment away from another live plan of ours on the same tab.
      const held = this.focusHolds.get(state.tabId);
      if ([...this.active].some(other => other !== state && other.tabId === state.tabId && other.attached
          && !(other === held && held.cancelled))) throw attachRefusal(error, "active_plan");
      try { await this.chrome.debugger.detach(target); }
      catch { throw attachRefusal(error, "another_debugger"); }
      if (held?.cancelled) await this.finishDetach(held);
      // A successful detach proves the busy session belonged to this extension.
      // Membership and cancellation may have changed while Chrome answered.
      await this.guard(state);
      try { await this.chrome.debugger.attach(target, "1.3"); }
      catch (retryError) { throw await this.attachRejection(state, retryError); }
    }
  }

  // Chrome rejects the attach if any document in the tab belongs to the
  // browser or to another extension at that moment. When the tab itself shows
  // a website, that is a passing state: Chrome was still replacing the previous
  // page, or another extension has a frame open in the website.
  async attachRejection(state, error) {
    const kind = attachFailureKind(error);
    if (kind !== "browser_page" && kind !== "extension_page") return error;
    const { url } = await this.chrome.tabs.get(state.tabId).catch(() => ({}));
    if (!/^https?:/.test(url)) return attachRefusal(error, "restricted_page");
    const refusal = attachRefusal(error, kind === "browser_page" ? "page_changing" : "extension_frame");
    if (kind === "browser_page" || !this.contract?.has(43)) return refusal;
    refusal.detail.remedy = refusal.detail.remedy.replace(/\.$/, `, ${LEAVE_WITH_NAVIGATE}`);
    if (state.plan.interaction_epoch === undefined) refusal.detail.page_counters = await this.pageCounters(state.tabId);
    return refusal;
  }

  // What a read would have said about the person's use of the page. It needs no
  // debugger, and lets the service decide to leave a page it can't read.
  async pageCounters(tabId) {
    try {
      const interaction_epoch = await bounded(this.epochs.sample(tabId, "extension_frame", true), "attach", COUNTERS_MS);
      return { interaction_epoch, observer_continuity: this.epochs.record(tabId).continuity };
    } catch { return undefined; }
  }

  // Chrome can report a block after the plan has removed its rules, when the
  // report no longer shows whose block it was. The guard's own record does.
  loadBlocked(tabId, frame) {
    const { loadBlocked, requestBlockedAt } = this.epochs.record(tabId);
    return loadBlocked || !!requestBlockedAt && webOrigin(frame.unreachableUrl)?.origin === requestBlockedAt;
  }

  // Chrome refuses to end our session while the tab holds a document that we may not
  // touch, for example another extension's frame. Mostly it ends the session itself then,
  // and its notice can come after the refusal, or even before its answer to our attach.
  //
  // A session that began in the very moment the frame came can stay (seen in Chrome 156
  // and 159). Chrome then refuses every command of ours for as long as it refuses to end
  // the session, so nothing of ours can happen in that tab, and other tabs have sessions
  // of their own. A failure here would cost every agent the connection. So the plan is
  // over, and the session is ended as soon as Chrome allows it.
  async letGoOfTab(state) {
    for (let left = SELF_END_MS / DETACH_RETRY_MS; ; left--) {
      try { await this.chrome.debugger.detach({ tabId: state.tabId }); return true; }
      catch (error) {
        const kind = attachFailureKind(error);
        if (!state.attached || kind === "not_attached" || kind === "tab_gone") return true;
        if (kind !== "extension_page" && kind !== "browser_page") throw error;
        if (state.sessionEnded) return true;
        if (left <= 0) { this.endLater(state.tabId); return false; }
      }
      await new Promise(resolve => setTimeout(resolve, DETACH_RETRY_MS));
      if (!state.attached) return true;
    }
  }

  // Until then the tab says what a read says about such a frame. Once the frame is gone,
  // the next plan's attach takes the session over (see attach), unless this was sooner.
  endLater(tabId, wait = LINGER_MS[0]) {
    clearTimeout(this.lingering.get(tabId));
    this.lingering.set(tabId, setTimeout(async () => {
      const again = () => this.endLater(tabId, Math.min(wait * 2, LINGER_MS[1]));
      const held = this.focusHolds.get(tabId);
      // A plan on this tab may have taken the session over, and ends it itself.
      if (held?.focusDetach || [...this.active].some(state => state.tabId === tabId && !(state === held && held.cancelled))) return again();
      try { await this.chrome.debugger.detach({ tabId }); }
      catch (error) {
        // Any other refusal doesn't say that the session is over.
        const kind = attachFailureKind(error);
        if (kind !== "not_attached" && kind !== "tab_gone") return again();
      }
      if (held?.cancelled) await this.finishDetach(held);
      this.sessionOver(tabId);
    }, wait));
  }

  sessionOver(tabId) {
    clearTimeout(this.lingering.get(tabId));
    this.lingering.delete(tabId);
  }

  finishDetach(state) {
    state.attached = false;
    state.frames?.close();
    this.epochs.endAction(state.inputAction);
    if (this.focusHolds.get(state.tabId) === state) this.sessionOver(state.tabId);
    this.forgetFocus(state);
    if (state.cancelled) this.active.delete(state);
    return state.navigationGuard?.close();
  }

  async detach(state) {
    state.cancelWait?.();
    if (state.cancelled) state.navigationGuard?.cancel();
    if (state.pendingRelease && this.connectionEpoch === state.epoch) {
      // Keep the native invocation slot occupied until Chrome settles, but
      // use the ordinary cancel deadline if Chrome never answers.
      await bounded(state.pendingRelease.settled, "cancel");
    }
    if (state.detaching) return state.detaching;
    if (!state.attached) return state.navigationGuard?.close();
    if (state.focusDetach) return bounded(state.focusDetach, "cancel", DETACH_MS);
    state.detaching = Promise.resolve().then(async () => {
      try {
        try { await this.releaseHeld(state); } finally {
          state.navigationNetwork?.close();
          // On cancel, disabling Fetch would release paused document requests
          // before the debugger detaches. Answer those already delivered and
          // keep checking new pauses until Chrome actually detaches.
          if (state.cancelled) await state.navigationGuard?.drain();
          else await state.navigationGuard?.finish();
        }
      } finally {
        probeReadDiagnostic("debugger_timing", { tabId: state.tabId, phase: "detach_start" });
        try {
          const parked = this.focusHolds.get(state.tabId) === state;
          const pending = this.letGoOfTab(state).then(confirmed => {
            if (!confirmed && parked) return;
            probeReadDiagnostic("debugger_timing", { tabId: state.tabId, phase: "detach_done" });
            return this.finishDetach(state);
          });
          if (parked) {
            state.focusDetach = pending;
            const clear = () => { state.focusDetach = undefined; };
            void pending.then(clear, clear);
          }
          await bounded(pending, "cancel", DETACH_MS);
        } finally { await state.navigationGuard?.close(); }
      }
    }).finally(() => { state.detaching = null; });
    return state.detaching;
  }

  // Release-only cleanup for presses and key-downs this plan dispatched on this
  // attachment whose release Chrome has not acknowledged. A refusal (the tab
  // left the Agent group, or the person used the page) must not leave a button
  // or key held. Only the matching release is sent, to the target its press
  // went to; the plan is never resumed and no other input is dispatched. A release Chrome did not
  // acknowledge, or one that can no longer be sent because the debugger is
  // gone, is reported as unconfirmed.
  async releaseHeld(state) {
    if (state.releasing) return state.releasing;
    if (!state.held?.size) return;
    state.releasing = (async () => {
      let unconfirmed = !state.attached;
      if (state.attached) {
        const popups = state.navigationGuard?.popups;
        for (const [key, { target, method, params, scope }] of [...state.held]) {
          if (popups) await this.guardCleanupRelease(popups);
          let mark;
          const frameId = scope?.frame.web_navigation_frame_id ?? 0;
          try {
            if (this.tabs.tabs.has(state.tabId)) {
              const declaration = await this.inputDeclaration(state, target, scope, { method, params }, false, 250);
              mark = await this.epochs.markInput(state.tabId, state.inputAction, frameId, declaration, true, performance.now() + 250);
              mark.dispatched();
            }
          } catch {
            // The press already happened. An unavailable observer cannot
            // prevent its owed release, but it cannot attribute that release.
            mark?.close();
            mark = undefined;
          }
          popups?.noteInput();
          try {
            const timestamp = mark?.timestamp ?? await this.epochs.cleanupTimestamp(state.tabId, frameId);
            await bounded(this.chrome.debugger.sendCommand(target, method, { ...params, timestamp }), "reply");
            state.held.delete(key);
          } catch { unconfirmed = true; }
          finally { mark?.close(); popups?.noteInput(); }
        }
      }
      if (unconfirmed) throw new Refusal("input_release_unconfirmed", undefined, { input_dispatched: true });
    })();
    return state.releasing;
  }

  // Without `limit` this takes the time that the plan has left. Then it refuses,
  // because events of input sent without a declaration count as the person's.
  async inputDeclaration(state, target, scope, command, rangeCanStepDown, limit) {
    let point;
    if (command.method === "Input.dispatchMouseEvent" && command.params.type !== "mouseMoved") {
      try {
        const read = async () => {
          if (!scope) {
            await this.guard(state);
            return cssInputPoint(await this.chrome.debugger.sendCommand(target, "Page.getLayoutMetrics", {}), command.params);
          }
          const { mappings } = await state.frames.read();
          return new FrameGeometry(state.frames, mappings).observerPoint(scope.frame, command.params);
        };
        point = await bounded(read(), "dispatch", limit ?? Math.max(1, Math.floor(state.replyDeadline - performance.now()) - MARK_ACK_MS));
      } catch (error) {
        if (error.reason === "dispatch_deadline" && limit === undefined) throw observerUnavailable("sample_timeout");
        // Without exact geometry, the command has no pointer expectations.
      }
    }
    return expectedInput(command, point, rangeCanStepDown);
  }

  async waitForInputStamp(state, frameId) {
    for (;;) {
      const { delay } = await this.epochs.inputStamp(state.tabId, frameId);
      if (delay === 0) return;
      const remaining = () => Math.floor(state.replyDeadline - performance.now());
      if (!Number.isFinite(delay) || delay + 250 >= remaining()) throw observerUnavailable("sample_timeout");
      await this.wait(state, delay);
      try {
        await bounded(this.epochs.check(state.tabId, state.plan.interaction_epoch, state.plan.observer_continuity), "reply", Math.max(0, remaining()));
      } catch (error) {
        if (error.reason === "reply_deadline") throw observerUnavailable("sample_timeout");
        throw error;
      }
    }
  }

  async guardCleanupRelease(popups) {
    // Leave time in the cancellation deadline for the actual release and detach.
    const budget = DEADLINES.cancel / 6;
    if (popups.wholeTreeCovered) return;
    try {
      const hint = this.tabs.membershipHintGeneration;
      const current = await bounded(popups.groupIsCurrent(), "cancel", budget);
      if (current && hint === this.tabs.membershipHintGeneration) return;
      this.tabs.custodyChanged();
      await bounded(popups.rearm(), "cancel", budget);
      const retryHint = this.tabs.membershipHintGeneration;
      const refreshed = await bounded(popups.groupIsCurrent(), "cancel", budget);
      if (refreshed && retryHint === this.tabs.membershipHintGeneration) return;
      this.tabs.custodyChanged();
    } catch { /* Without a confirmed inventory, keep the policy but remove the tab exemptions. */ }
    try { await bounded(popups.coverWholeTree(), "cancel", budget); }
    catch { /* Chrome may reject even the fallback; still release the held input. */ }
  }

  observeGroupMembers(members) {
    // The rules can agree with Chrome even when the groups differ from our
    // recorded tabs. Do not disclose a blocked destination in that case.
    const recorded = this.tabs.tabs;
    if (members.length !== recorded.size || members.some(tab => !recorded.has(tab.id))) this.tabs.custodyChanged();
    this.groupInventory = new Map(members.map(tab => [tab.id, this.tabs.groups.of(tab)]));
  }

  isGroupHintTab(tabId) {
    // Inventories can see group members before the extension records them.
    // Use those IDs only to invalidate custody, never to authorize input.
    return this.tabs.tabs.has(tabId) || this.tabs.groups.keeps(this.groupInventory.get(tabId));
  }

  observeGroupTab(tabId, tab) {
    // The settle poll can see a withdrawal between eligibility checks. A
    // single-tab sample says nothing about the other recorded members.
    if (this.tabs.tabs.has(tabId) && !this.tabs.groups.of(tab)) this.tabs.custodyChanged();
  }

  async cancel(state) {
    state.cancelled = true;
    // A plan that left its page attaches while it runs. An attachment that
    // still comes is given back at once, and only then is the tab free.
    if (state.attachSettled === false) await bounded(state.attaching, "cancel", DETACH_MS);
    await this.detach(state);
  }

  async finish(state) {
    if (this.keepsFocus(state)) {
      try { await this.parkFocus(state); } finally { if (!state.attached) this.active.delete(state); }
      return;
    }
    try { await this.detach(state); } finally {
      if (!state.attached) this.active.delete(state);
    }
  }

  async wait(state, milliseconds) {
    this.alive(state);
    let timer;
    try {
      await new Promise((resolve, reject) => {
        state.cancelWait = () => reject(this.stopped(state));
        // Keep the debugger attached while the renderer draws, without sending
        // a command to the page. Cleanup wakes the wait without a polling delay.
        timer = setTimeout(resolve, Math.max(0, Math.min(milliseconds, 2000)));
      });
    } finally {
      clearTimeout(timer);
      delete state.cancelWait;
    }
    await this.guard(state);
    return {};
  }

  async execute(state) {
    state.replyDeadline = performance.now() + DEADLINES.reply;
    state.custodyGeneration = this.tabs.custodyGeneration;
    const p = state.plan;
    if (p.action === "release_tab") return this.releaseTab(state);
    await this.guard(state);
    if (p.action === "cdp") this.noteUse(state.route, state.tabId, state.tabRecord);
    if (p.action === "present") {
      const { tabId, record } = await this.tabs.resolve(p.tab);
      state.tabId = tabId;
      state.tabRecord = record;
      await this.guard(state);
      this.noteUse(state.route, tabId, record);
      // Only explicit present and popup focus restore (events.mjs) may
      // activate a tab or focus a window. Reads and page input stay in the background.
      state.input = true;
      try {
        await bounded(this.chrome.tabs.update(state.tabId, { active: true }), "reply");
      } catch {
        throw new Refusal("present_failed");
      }
      const tab = await this.guard(state);
      try {
        await bounded(this.chrome.windows.update(tab.windowId, { focused: true }), "reply");
      } catch {
        throw new Refusal("present_failed");
      }
      this.alive(state);
      return { tab: p.tab, connection_epoch: state.epoch };
    }
    if (p.action === "status") {
      const visible = [];
      // list() has just checked each member's membership; checking it again
      // per tab would double the Chrome calls for nothing.
      const tabs = await this.tabs.list();
      this.alive(state);
      for (const tab of tabs) {
        if (this.tabs.tabs.get(tab.tabId)?.handle !== tab.tab) continue;
        const owner = this.claims.get(tab.tabId);
        if (owner && owner !== state.route || !owner && tab.kind !== "handed") continue;
        visible.push({ tab: tab.tab, claimed: owner === state.route, handed: tab.kind === "handed", interaction_epoch: this.epochs.record(tab.tabId).epoch, ...(tab.site !== undefined && { site: tab.site }) });
      }
      // Replies carry the revision both sides know, which hides an extension
      // newer than the service. Contract 41 also learns the real one here.
      return { tabs: visible, connection_epoch: state.epoch, ...(this.contract.has(41) && { installed_revision: EXTENSION_REVISION }) };
    }
    if (p.action === "release_focus") {
      for (const held of [...this.focusHolds.values()]) {
        if (held.route === state.route && held.plan.tab === p.tab) await this.endFocus(held.tabId);
      }
      return { tab: p.tab, connection_epoch: state.epoch };
    }
    if (p.action === "close") {
      await this.release(state.route);
      return { connection_epoch: state.epoch };
    }
    if (p.action === "open_tab") {
      try { return await this.openTab(state); }
      catch (error) {
        // Nothing here closes a tab, so a refusal says that one stayed open.
        const opened = state.tabId ?? error.openedTabId;
        if (opened !== undefined && this.contract?.has(43)
            && await bounded(this.chrome.tabs.get(opened), "cancel").then(() => true, () => false)) {
          error.detail = { ...error.detail, tab_left_open: true };
        }
        throw error;
      }
    }
    if (p.action === "claim_tab") {
      const tab = await this.tabs.resolve(p.tab);
      if (this.tabs.tabs.get(tab.tabId) !== tab.record || tab.record.handle !== p.tab) throw notInGroup();
      const owner = this.claims.get(tab.tabId);
      if (owner && owner !== state.route) throw new Refusal("tab_claimed_by_other_route");
      if (!owner && tab.kind !== "handed") throw new Refusal("tab_not_handed");
      this.alive(state);
      this.claim(tab.tabId, state.route);
      this.noteUse(state.route, tab.tabId, tab.record);
      state.tabId = tab.tabId;
      state.tabRecord = tab.record;
      await this.guard(state);
      await this.epochs.install(tab.tabId);
      this.alive(state);
      if (this.tabs.tabs.get(tab.tabId) !== tab.record) throw notInGroup();
      return { tab: tab.handle, interaction_epoch: this.epochs.record(tab.tabId).epoch, connection_epoch: state.epoch };
    }
    try {
      if (state.extensionFrame) await this.leavePage(state);
      const result = await this.executeCommands(state);
      state.completed = true;
      return result;
    } catch (error) {
      if (state.pageLeft && !state.navigationDispatched) error.detail = { ...error.detail, page_left: true };
      if (state.attachSettled === false) {
        state.cancelled = true;
        this.noteAttachment(state, error);
      }
      throw error;
    }
  }

  async openTab(state) {
    const p = state.plan;
    if (p.opener_tab) {
      const opener = await this.tabs.resolve(p.opener_tab);
      if (this.claims.get(opener.tabId) !== state.route) throw new Refusal("tab_not_claimed");
    }
    const tab = await this.tabs.open(p, this.lastUsed.get(state.route));
    // The call can end while Chrome makes the tab. Without a claim, status would
    // never name it, so it leaves the group. It stays open: nothing here closes a tab.
    if (state.cancelled || this.connectionEpoch !== state.epoch) await this.returnOpened(tab.tabId, tab.record);
    state.tabId = tab.tabId;
    state.tabRecord = tab.record;
    this.alive(state);
    if (this.tabs.tabs.get(tab.tabId) !== tab.record) throw notInGroup();
    this.claim(tab.tabId, state.route);
    this.noteUse(state.route, tab.tabId, tab.record);
    if (!p.opener_tab && (!p.url || p.url === "about:blank")) this.blankNavigations.set(tab.tabId, state.route);
    await this.guard(state);
    await this.epochs.install(tab.tabId);
    this.alive(state);
    if (this.tabs.tabs.get(tab.tabId) !== tab.record) throw notInGroup();
    return { tab: tab.handle, interaction_epoch: this.epochs.record(tab.tabId).epoch, connection_epoch: state.epoch };
  }

  async executeCommands(state) {
    try {
      return await this.runCommands(state);
    } catch (error) {
      this.settleClickNavigation(state, false);
      await this.releaseHeld(state);
      try { if (!state.cancelled) await this.finishNavigation(state, state.input || state.navigationDispatched); }
      catch (guardError) {
        if (!(error instanceof SettleTabReadFailure) && error.reason !== "type_focus_not_ready" && isNavigationBlock(guardError.reason)) error = guardError;
      }
      if (error instanceof Refusal) {
        if (state.input) error.detail.input_dispatched = true;
        if (state.downloadObservation) error.detail.download_observation = state.downloadObservation;
      }
      throw error;
    } finally {
      this.settleClickNavigation(state, false);
      await this.releaseHeld(state);
    }
  }

  captureNavigationCustody(state, tabId) {
    const record = this.tabs.tabs.get(tabId);
    const group = this.tabs.groups.get(record?.groupId);
    // A tab can leave and return with the same route holding it again. A new
    // handover does not restore permission to describe an earlier action.
    const stillHeld = () => this.tabs.custodyGeneration === state.custodyGeneration
      && this.connectionEpoch === state.epoch && this.tabs.groups.keeps(group)
      && this.tabs.tabs.get(tabId) === record && this.claims.get(tabId) === state.route;
    if (!record || !stillHeld()) return null;
    return {
      current: stillHeld,
      verify: async () => {
        if (!stillHeld()) return false;
        try { await bounded(this.tabs.eligible(tabId), "cancel"); }
        catch { return false; }
        return stillHeld();
      },
    };
  }

  async startNavigation(state) {
    const policy = state.plan.navigation_guard;
    if (!policy || state.navigationGuard) return;
    const root = { tabId: state.tabId };
    try {
      const popups = await this.popupNavigationRules.reserve(state.tabId, policy, async changed => {
        this.alive(state);
        const remaining = Math.floor(state.replyDeadline - performance.now());
        if (remaining <= 0) throw navigationGuardBusy();
        try {
          const cancelled = new Promise((_, reject) => {
            state.cancelWait = () => reject(this.stopped(state));
          });
          await bounded(Promise.race([changed, cancelled]), "reply", remaining);
          this.alive(state);
        } catch (error) {
          if (error.reason === "reply_deadline") throw navigationGuardBusy();
          throw error;
        } finally { delete state.cancelWait; }
      }, () => this.tabs.groups.ids());
      try { this.alive(state); } catch (error) { await popups.release(); throw error; }
      state.navigationGuard = new NavigationGuard(this.chrome, state.tabId, policy, popups,
        tabId => this.captureNavigationCustody(state, tabId),
        origin => { this.epochs.record(state.tabId).requestBlockedAt = origin; }, this.contract.has(43),
        (frameId, documentId) => this.epochs.embeddedLoadStopped(state.tabId, frameId, documentId));
      state.frames ??= new Frames(this.chrome, state, () => this.guard(state), this.peers);
      await popups.arm();
      await state.frames.guardNavigations(state.navigationGuard);
      // The first plan of a call exists to see what the page does when it gets
      // focus. A single request it starts then is what the wait is for.
      state.navigationNetwork = watchNetwork(this.chrome, root, true, state.plan.focus_hold === "begin" ? 0 : 1);
      await state.navigationNetwork.ready();
      state.navigationGuard.check();
    } catch (error) {
      if (error instanceof Refusal) throw error;
      throw commandRefusal(error);
    }
  }

  async finishNavigation(state, settle) {
    if (!state.navigationGuard) return;
    if (!state.navigationFinish) {
      state.navigationFinish = (async () => {
        let tabReadFailed = false;
        try {
          if (settle && !state.cancelled && state.navigationNetwork) {
            const result = await settlePage(this.chrome, { tabId: state.tabId }, state.plan.navigation_guard.settle, async () => {
              await this.guard(state);
              state.navigationGuard.check(state.navigationDispatched);
            }, { network: state.navigationNetwork, observeTab: (tabId, tab) => this.observeGroupTab(tabId, tab) });
            state.navigationSettled = result.settled;
          }
        } catch (error) {
          tabReadFailed = error instanceof SettleTabReadFailure;
          throw error;
        } finally {
          state.navigationNetwork?.close();
          if (!state.cancelled) await state.navigationGuard.finish();
          // A failed read of the acted-on tab takes precedence over a recorded
          // block, even if the blocked tab is still claimed by this route.
          if (!tabReadFailed) state.navigationGuard.check(state.navigationDispatched);
        }
      })();
    }
    return state.navigationFinish;
  }

  async checkNavigationBaseline(state, target) {
    if (Number.isSafeInteger(state.plan.interaction_epoch)) {
      await this.epochs.check(state.tabId, state.plan.interaction_epoch, state.plan.observer_continuity);
    } else {
      // Two documents can be left without observation. An openerless
      // agent-created blank tab: HTTP host permissions alone do not guarantee
      // script access there. And Chrome's error page: no observer can run on
      // it and it holds nothing of the person's, so requiring one would keep
      // the tab from ever leaving it. A blank page that this extension put into
      // the tab a moment ago holds nothing of theirs either.
      const tree = await bounded(this.chrome.debugger.sendCommand(target, "Page.getFrameTree", {}), "reply");
      await this.guard(state);
      const openedBlank = this.blankNavigations.get(state.tabId) === state.route && this.tabs.tabs.get(state.tabId)?.kind === "opened";
      if (!isErrorPage(tree.frameTree?.frame)
          && (tree.frameTree?.frame?.url !== BLANK || !openedBlank && !await this.showsEmptied(state))) throw observerUnavailable();
    }
    await this.guard(state);
    if (Number.isSafeInteger(state.plan.interaction_epoch) && state.plan.observer_continuity !== this.epochs.record(state.tabId).continuity) throw observerUnavailable();
  }

  async runCommands(state) {
    const results = [];
    let frameMappings;
    let errorPage;
    let previousCapture;
    if (state.plan.commands.some(command => command.frame_id || ["Page.getFrameTree", "DOM.getNodeForLocation", FRAME_RECTS_METHOD].includes(command.method))) {
      state.frames ??= new Frames(this.chrome, state, () => this.guard(state), this.peers);
      await state.frames.start();
    }
    let readObservation = null;
    let preSampleAttempted = false;
    let readFailure;
    const hasInput = state.plan.commands.some(command => classifyCommand(command, state.boundNativeSelect, state.revision45, state.revision46) === "input");
    // A focus result can authorize later input, but taking the sample is not input.
    const needsInputBaseline = hasInput || state.plan.commands.some(command => [HAS_FOCUS_METHOD, TYPE_CLEAR_STATE_METHOD].includes(command.method));
    const focusPreparation = state.plan.commands.length === 1 && state.plan.commands[0].method === FOCUS_EMULATION;
    // The steps of one input follow each other at once: a page that isn't drawn by then refuses them.
    const needsPaint = command => FRAME_INPUT_METHODS.has(command.method) || command.method === EDIT_TEXT_METHOD;
    const drawsFirst = !state.plan.commands.some(needsPaint);
    const paintedFrames = new Set();
    const hasRead = state.plan.commands.some(command => ["Accessibility.getFullAXTree", "DOM.getFlattenedDocument", "DOM.getOuterHTML", "Page.captureScreenshot"].includes(command.method));
    const metadataOnly = !needsInputBaseline && !hasRead && state.plan.commands.every(command => classifyCommand(command, state.boundNativeSelect, state.revision45, state.revision46) === "read");
    const baseline = this.baselines.get(state.tabId);
    probeReadDiagnostic("plan_baseline", { tabId: state.tabId, hasInput, hasRead, baselinePresent: !!baseline, baselineEpoch: baseline?.epoch, planEpoch: state.plan.interaction_epoch, commandCount: state.plan.commands.length });
    if (needsInputBaseline && (!baseline || !Number.isSafeInteger(state.plan.interaction_epoch) || baseline.epoch !== state.plan.interaction_epoch)) {
      const reason = !baseline ? "baseline_missing" : !Number.isSafeInteger(state.plan.interaction_epoch) ? "plan_epoch_missing" : "epoch_mismatch";
      probeReadDiagnostic("input_baseline_refused", { tabId: state.tabId, reason, baselinePresent: !!baseline, baselineEpoch: baseline?.epoch, planEpoch: state.plan.interaction_epoch, continuity: baseline?.continuity });
      if (this.epochs.record(state.tabId).coverageLost) throw observerUnavailable(this.epochs.record(state.tabId).observerProblem);
      throw new Refusal("fresh_read_required");
    }
    if (needsInputBaseline && (!Number.isSafeInteger(state.plan.observer_continuity) || state.plan.observer_continuity !== baseline.continuity || state.plan.observer_continuity !== this.epochs.record(state.tabId).continuity)) {
      probeReadDiagnostic("input_baseline_refused", { tabId: state.tabId, reason: "observer_unavailable", planContinuity: state.plan.observer_continuity, baselineContinuity: baseline.continuity, continuity: this.epochs.record(state.tabId).continuity });
      throw observerUnavailable(this.epochs.record(state.tabId).observerProblem);
    }
    let skipLineBreakRelease = false;
    for (const [index, planned] of state.plan.commands.entries()) {
      this.settleClickNavigation(state, true);
      let command = { ...planned, params: resolveParams(planned.params, results) };
      const focusCheck = command.method === HAS_FOCUS_METHOD;
      const clearState = command.method === TYPE_CLEAR_STATE_METHOD;
      const prepareClear = command.method === PREPARE_TYPE_CLEAR_METHOD;
      await this.guard(state);
      if (skipLineBreakRelease) {
        skipLineBreakRelease = false;
        results.push({ result: {} });
        continue;
      }
      // The prepare command selected the ordinary field in the DOM. Only
      // editor surfaces need the platform select-all key pair.
      if (command.method === "Input.dispatchKeyEvent" && command.params.code === "KeyA"
          && command.params.modifiers === 0
          && planned.params.modifiers?.path?.join(".") === "result.value.modifiers"
          && state.plan.commands[planned.params.modifiers?.$result]?.method === PREPARE_TYPE_CLEAR_METHOD) {
        results.push({ result: {} });
        previousCapture = undefined;
        continue;
      }
      const kind = classifyCommand(command, state.boundNativeSelect, state.revision45, state.revision46);
      const labelledOption = state.revision45 && command.method === NATIVE_SELECT_METHOD;
      const checkInput = kind === "input" || focusCheck || clearState;
      const rootRead = kind === "read" && !needsInputBaseline;
      const scope = command.frame_id ? await state.frames.resolve(command, rootRead) : null;
      const target = scope?.target ?? { tabId: state.tabId };
      const frameId = scope?.frame.web_navigation_frame_id ?? 0;
      let inputMark;
      if (!needsInputBaseline && hasRead && kind === "read" && !preSampleAttempted) {
        preSampleAttempted = true;
        try {
          const epoch = await this.epochs.sample(state.tabId, "pre_read", true);
          readObservation = { epoch, continuity: this.epochs.record(state.tabId).continuity };
        } catch (error) {
          // A failed pre-read interaction sample cannot authorize later input.
          readFailure = diagnosticReason(error);
          probeReadDiagnostic("sample_failed", { tabId: state.tabId, stage: "pre_read", reason: readFailure });
        }
      }
      try {
        if (command.method === NATIVE_SELECT_METHOD) {
          // Use Chrome's own DOM setters and getters, not the page's wrappers.
          // The caller cannot supply a context, object id or function.
          await state.frames.send(target, "Runtime.enable");
          const { executionContextId } = await state.frames.send(target, "Page.createIsolatedWorld", { frameId: scope.frame.frame_id, worldName: "cerebellum-native-selection" });
          if (!Number.isSafeInteger(executionContextId) || executionContextId <= 0) throw new Error("Isolated world unavailable");
          const { object } = await state.frames.send(target, "DOM.resolveNode", { backendNodeId: command.params.backendNodeId, executionContextId });
          if (typeof object?.objectId !== "string" || !object.objectId) throw new Error("Native option unavailable");
          const params = { objectId: object.objectId, functionDeclaration: LEGACY_CHOOSE_OPTION, returnByValue: true };
          if (state.boundNativeSelect) {
            const { object: select } = await state.frames.send(target, "DOM.resolveNode", { backendNodeId: command.params.selectBackendNodeId, executionContextId });
            if (typeof select?.objectId !== "string" || !select.objectId) throw new Error("Native select unavailable");
            params.arguments = [{ objectId: select.objectId }];
            params.functionDeclaration = CHOOSE_OPTION;
            if (labelledOption) {
              params.functionDeclaration = LABELLED_CHOOSE_OPTION;
              params.arguments.push({ value: command.params.optionLabel });
            }
          }
          await state.frames.resolve(command);
          command = { ...command, method: "Runtime.callFunctionOn", params };
        }
        const discharged = releaseDischarged(command);
        const pressed = discharged && state.held?.get(discharged);
        const click = discharged?.startsWith("mouse:") && pressed && pressed.target.sessionId === target.sessionId && pressed.params.x === command.params.x && pressed.params.y === command.params.y
          ? await this.observeClickRelease(state, target, scope) : null;
        const paintKey = JSON.stringify([target.sessionId, scope?.frame.frame_id, scope?.frame.loader_id]);
        const checkPaint = needsPaint(command) && !paintedFrames.has(paintKey);
        if (checkPaint) {
          // The waiting plan ran before Rust's live hit and classification
          // checks. Here, if the frame has not painted yet, refuse rather than
          // wait, because the point Rust checked would be stale by then.
          await requirePaintedFrame(this.chrome, target, scope?.frame, () => this.guard(state), false);
          if (scope) await state.frames.resolve(command);
          paintedFrames.add(paintKey);
        }
        if (checkInput) {
          await this.epochs.check(state.tabId, state.plan.interaction_epoch, state.plan.observer_continuity);
          if (this.epochs.record(state.tabId).continuity !== baseline.continuity) throw observerUnavailable();
        }
        await this.guard(state);
        if (checkInput && this.epochs.record(state.tabId).epoch !== state.plan.interaction_epoch) throw this.epochs.moved(state.tabId);
        if (checkInput && this.epochs.record(state.tabId).continuity !== baseline.continuity) throw observerUnavailable();
        if (kind === "navigate") await this.checkNavigationBaseline(state, target);
        if (state.plan.navigation_guard && !state.navigationGuard && (kind === "input" || kind === "navigate")) {
          await this.startNavigation(state);
          if (scope) await state.frames.resolve(command);
          if (kind === "input") await this.epochs.check(state.tabId, state.plan.interaction_epoch, state.plan.observer_continuity);
          await this.guard(state);
          if (kind === "input" && this.epochs.record(state.tabId).epoch !== state.plan.interaction_epoch) throw this.epochs.moved(state.tabId);
          if (kind === "input" && this.epochs.record(state.tabId).continuity !== baseline.continuity) throw observerUnavailable();
          // Installing the rules can wait for another action's rules to go.
          if (kind === "navigate") await this.checkNavigationBaseline(state, target);
        }
        const popups = (kind === "input" || kind === "navigate") && state.navigationGuard?.popups;
        const { clickTarget, ...mouseParams } = command.method === "Input.dispatchMouseEvent" ? command.params : {};
        const { focusBackendNodeId, clearKind, ...keyboardParams } = command.params;
        const lineBreak = command.method === "Input.dispatchKeyEvent" && isNeutralEditorKey(command.params) && command.params.commands[0] === "insertLineBreak";
        if (focusBackendNodeId !== undefined) command = { ...command, params: keyboardParams };
        if (pressed?.focusBackendNodeId !== undefined) command = { ...command, params: pressed.params };
        const editsText = command.method === EDIT_TEXT_METHOD;
        let editField;
        const markedInput = isMarkedInput(command.method);
        const stampedInput = FRAME_INPUT_METHODS.has(command.method);
        if (stampedInput) await this.waitForInputStamp(state, frameId);
        const owedKey = command.method === "Input.dispatchKeyEvent" && !!releaseOwed(command);
        let reviewRangeDown = focusBackendNodeId !== undefined && isRangeDownKey(command);
        let groupChecks = 0;
        let pressGuard;
        let retryingHint = false;
        let omitLineBreak = false;
        // The page's thread can be preempted during the short clock measurement
        // that places the stamp. Refusing at once would leave a pressed button
        // whose release was never attributed, so measure again, but not forever.
        let stampRetries = 2;
        for (;;) {
          state.navigationGuard?.check(state.navigationDispatched);
          const membershipHint = this.tabs.membershipHintGeneration;
          let current = true;
          if (popups) {
            const remaining = Math.floor(state.replyDeadline - performance.now());
            if (remaining <= 0) throw navigationGuardBusy();
            // Ask Chrome even when there was no group event, but leave the
            // renderer hit test last so a layout change during the query cannot stale it.
            groupChecks++;
            current = await bounded(popups.groupIsCurrent(), "reply", remaining);
          }
          let rangeCanStepDown = false;
          if (current && markedInput) {
            if (reviewRangeDown) rangeCanStepDown = await frameRangeDownFocus(state.frames, scope, planned, focusBackendNodeId) === "can_step_down";
            const declaration = await this.inputDeclaration(state, target, scope, command, rangeCanStepDown);
            if (!popups) await this.guard(state);
            inputMark = await this.epochs.markInput(state.tabId, state.inputAction, frameId, declaration, stampedInput, state.replyDeadline, stampRetries > 0);
            if (!inputMark) {
              stampRetries--;
              // The repeat starts from the top, so it gets its own group checks.
              groupChecks = 0;
              await this.waitForInputStamp(state, frameId);
              continue;
            }
          }
          if (current && clickTarget) {
            const { mappings } = await state.frames.read();
            pressGuard = await new FrameGeometry(state.frames, mappings).hit({ x: mouseParams.x, y: mouseParams.y }, scope.frame, clickTarget);
          }
          if (current && editsText) editField = await prepareEditText(state.frames, scope, planned);
          if (current && focusBackendNodeId !== undefined) {
            if (lineBreak) {
              const targetKind = await frameLineBreakTarget(state.frames, scope, planned, focusBackendNodeId);
              if (targetKind !== "single_line" && targetKind !== "multiline") throw new Refusal("type_focus_not_ready");
              omitLineBreak = targetKind === "single_line";
            } else if (rangeCanStepDown) {
              const focus = await frameRangeDownFocus(state.frames, scope, planned, focusBackendNodeId);
              if (!focus) throw new Refusal("type_focus_not_ready");
              if (focus !== "can_step_down") {
                // The range can change while the mark is being acknowledged.
                // Drop its slot and repeat the final checks without it.
                inputMark.close();
                inputMark = undefined;
                reviewRangeDown = false;
                await this.waitForInputStamp(state, frameId);
                continue;
              }
            } else if (clearKind === undefined && !await (owedKey ? frameWatchesKey : frameHasFocus)(state.frames, scope, planned, focusBackendNodeId)) throw new Refusal("type_focus_not_ready");
            if (clearKind !== undefined) {
              // The page can refill after the clear operation finishes. Sample both
              // focus and emptiness as the final renderer check before typing.
              const cleared = await frameTypeClearState(state.frames, scope, planned, focusBackendNodeId, clearKind === "field" ? "replace" : "read");
              if (cleared?.kind !== clearKind || !(cleared.empty === true || clearKind === "field" && cleared.selected === true)) throw new Refusal("type_clear_not_ready");
            }
          }
          // Without an interaction epoch, nothing later notices that the
          // person has loaded a page in this tab since the check above.
          if (current && kind === "navigate" && !Number.isSafeInteger(state.plan.interaction_epoch)) await this.checkNavigationBaseline(state, target);
          // Renderer checks are the last awaits before dispatch. A later hint
          // can veto the membership sample; any retry also repeats the renderer check.
          if (popups && membershipHint !== this.tabs.membershipHintGeneration) {
            if (groupChecks >= 2) throw new Refusal("interaction_epoch_changed");
            inputMark?.close();
            inputMark = undefined;
            retryingHint = true;
            continue;
          }
          if (!current) {
            this.tabs.custodyChanged();
            if (retryingHint || ((clickTarget || editsText || focusBackendNodeId !== undefined) && groupChecks >= 2)) throw new Refusal("interaction_epoch_changed");
            const remaining = Math.floor(state.replyDeadline - performance.now());
            if (remaining <= 0) throw navigationGuardBusy();
            await bounded(popups.rearm(), "reply", remaining);
            if (scope) await state.frames.resolve(planned);
            if (kind === "navigate") await this.checkNavigationBaseline(state, target);
            else {
              await this.epochs.check(state.tabId, state.plan.interaction_epoch, state.plan.observer_continuity);
              await this.guard(state);
            }
            continue;
          }
          if (popups || clickTarget || inputMark) {
            this.alive(state);
            if (!popups && inputMark && membershipHint !== this.tabs.membershipHintGeneration) throw new Refusal("interaction_epoch_changed");
            if (this.claims.get(state.tabId) !== state.route) throw new Refusal(clickTarget ? "interaction_epoch_changed" : "tab_not_claimed");
            if (Number.isSafeInteger(state.plan.interaction_epoch)) {
              const record = this.epochs.record(state.tabId);
              if (record.epoch !== state.plan.interaction_epoch) throw this.epochs.moved(state.tabId);
              if (record.continuity !== state.plan.observer_continuity) throw observerUnavailable();
            }
          }
          break;
        }
        state.navigationGuard?.check(state.navigationDispatched);
        if (omitLineBreak) {
          // A neutral line-break command can submit a single-line form. The
          // focus sample verified the bound input; omit both validated keys.
          skipLineBreakRelease = true;
          results.push({ result: {} });
          previousCapture = undefined;
          continue;
        }
        if (clickTarget) command = { ...command, params: mouseParams };
        editField?.current();
        inputMark?.dispatched();
        const priorInput = state.input;
        if (kind === "input" && command.method !== FOCUS_EMULATION) state.input = true;
        if (kind === "navigate") {
          state.navigationDispatched = true;
          this.blankNavigations.delete(state.tabId);
          this.emptied.delete(state.tabId);
          this.navigation.set(state.tabId, { state, frameId, started: false, url: command.params.url, deadline: Date.now() + 30000 });
        }
        // A press or key-down owes its release from before it is sent until
        // Chrome acknowledges that release (see releaseHeld).
        const owed = releaseOwed(command);
        if (owed) (state.held ??= new Map()).set(owed.key, { target, ...owed.release, focusBackendNodeId, scope, pressGuard, priorInput });
        let result;
        if (kind === "wait") {
          result = await this.wait(state, command.params.ms);
        } else if (focusCheck) {
          result = { result: { value: await frameHasFocus(state.frames, scope, planned, command.params.backendNodeId) } };
        } else if (clearState || prepareClear) {
          let value;
          if (prepareClear) popups?.noteInput();
          try {
            value = await frameTypeClearState(state.frames, scope, planned, command.params.backendNodeId, prepareClear ? "prepare" : "read");
          } finally {
            if (prepareClear) popups?.noteInput();
          }
          if (!value) throw new Refusal("type_clear_not_ready");
          if (prepareClear && value.kind === "mirror") {
            // The renderer found no document area for this input and did not
            // select anything. Stop the plan before any clear key is sent.
            state.input = priorInput;
            throw new Refusal("type_clear_not_ready", undefined, { input_dispatched: state.input });
          }
          result = { result: { value } };
        } else if (editsText) {
          popups?.noteInput();
          let value;
          try {
            value = await runEditText(this.chrome, target, editField, command.params, inputMark.request);
          } finally {
            inputMark.close();
            inputMark = undefined;
            popups?.noteInput();
          }
          // The function itself says that the page never got the text.
          if (!["verified", "unconfirmed"].includes(value)) state.input = priorInput;
          result = { result: { value } };
        } else if (command.method === "Extension.settle") {
          result = await settlePage(this.chrome, target, command.params, () => this.guard(state),
             { observeTab: (tabId, tab) => this.observeGroupTab(tabId, tab) });
        } else if (command.method === "Page.getFrameTree" && !scope) {
          const observed = await state.frames.read();
          result = { frameTree: observed.tree, frame_coverage_complete: observed.coverageComplete };
          frameMappings = observed.mappings;
          errorPage = isErrorPage(observed.tree.frame) && (this.loadBlocked(state.tabId, observed.tree.frame) ? "blocked" : "not_loaded");
        } else if (command.method === "DOM.getNodeForLocation") {
          const { mappings } = await state.frames.read();
          result = await new FrameGeometry(state.frames, mappings).hit({ x: command.params.x, y: command.params.y }, scope?.frame);
        } else if (command.method === FRAME_RECTS_METHOD) {
          result = await screenshotFrameRects(state.frames, command.params);
          const opening = state.plan.commands[results.length - 2];
          if (previousCapture && opening?.method === FRAME_RECTS_METHOD
              && JSON.stringify(opening.params) === JSON.stringify(command.params)) {
            const retry = await retryExpiredScreenshot(state.frames, command.params, results.at(-2).result, result,
              () => state.frames.send(target, "Page.captureScreenshot", previousCapture));
            if (retry) {
              results.at(-2).result = retry.before;
              results.at(-1).result = retry.image;
              result = retry.after;
            }
          }
        } else {
          if (click) state.clickObservation = click;
          if (kind === "input") state.navigationGuard?.popups.noteInput();
          try {
            // Option text can have a space in its own node between two spans.
            // The default DOM read omits that node, which would join the words.
            const params = stampedInput ? { ...command.params, timestamp: inputMark.timestamp }
              : state.revision45 && command.method === "DOM.enable" ? { ...command.params, includeWhitespace: "all" }
              : command.params;
            if (drawsFirst && command.method === FOCUS_EMULATION) await drawBeforeFocus(this.chrome, state.tabId, target, scope?.frame, () => this.guard(state));
            result = await bounded(this.chrome.debugger.sendCommand(target, command.method, params), "reply");
          } finally {
            inputMark?.close();
            inputMark = undefined;
            if (kind === "input") state.navigationGuard?.popups.noteInput();
            if (discharged?.startsWith("mouse:")) state.popupAttributionEnded = true;
          }
          if (focusPreparation) {
            await requirePaintedFrame(this.chrome, target, scope?.frame, () => this.guard(state), true);
          }
        }
        if (discharged) state.held?.delete(discharged);
        if (labelledOption && !result.exceptionDetails && result.result?.value?.optionLabelChanged === true) {
          state.input = priorInput;
        }
        if (pressed?.pressGuard) {
          let receipt = "unseen";
          try {
            const reply = await state.frames.send(pressed.target, "Runtime.callFunctionOn", pressed.pressGuard);
            if (!reply.exceptionDetails) receipt = reply.result?.value ?? "unseen";
          } catch (error) {
            // Navigation can destroy the world after a click. Other failures
            // to read it do not confirm whether the press reached the target.
            if (/^(Could not find object with given id|Cannot find context with specified id|Execution context was destroyed|Inspected target navigated or closed|No session with given id|The debugger was detached from the tab)\.?$/i.test(debuggerError(error).message)) receipt = "gone";
          }
          if (receipt === "stopped") {
            state.input = pressed.priorInput;
            throw new Refusal("target_moved", undefined, { input_dispatched: state.input });
          }
          if (receipt === "unseen") result = { ...result, press_guard: "unseen" };
        }
        const readbackNode = command.method === "Input.insertText" || isCharInput(command) ? focusBackendNodeId
          : editsText && result.result.value === "verified" ? command.params.backendNodeId : pressed?.focusBackendNodeId;
        if (readbackNode !== undefined) {
          let confirmed = false;
          try {
            const readFocus = isFocusTraversalPair(state.plan.commands[index - 1], planned) ? frameConfirmsTabFocus
              : pressed ? frameConfirmsKey : frameHasFocus;
            confirmed = await readFocus(state.frames, scope, planned, readbackNode);
          } catch { /* The original frame or node may no longer be reachable. */ }
          if (!confirmed) throw new Refusal("type_focus_not_ready");
        }
        state.navigationGuard?.check(state.navigationDispatched);
        if (scope) await state.frames.resolve(command, rootRead);
        results.push({ result });
        previousCapture = !scope && command.method === "Page.captureScreenshot" ? command.params : undefined;
      } catch (error) {
        this.settleClickNavigation(state, false);
        if (error instanceof Refusal) throw error;
        results.push({ error: debuggerError(error) });
        break;
      } finally {
        inputMark?.close();
      }
      await this.guard(state);
    }
    await this.guard(state);
    await this.waitForClickDownload(state);
    await this.finishNavigation(state, true);
    await this.guard(state);
    // Membership is checked again after observation, immediately before content
    // leaves the adapter. A refused input never creates a new read baseline.
    let epoch;
    let covered = true;
    let observerProblem;
    try { epoch = await this.epochs.sample(state.tabId, "post_plan", metadataOnly); } catch (error) {
      readFailure = diagnosticReason(error);
      probeReadDiagnostic("sample_failed", { tabId: state.tabId, stage: "post_plan", reason: readFailure });
      if (needsInputBaseline) throw error;
      covered = false;
      observerProblem = error.detail?.observer_problem;
    }
    await this.guard(state);
    // Chrome can send the navigation and download events in either order.
    // Resolve the candidate before comparing epochs or exposing any result.
    this.settleClickNavigation(state, true);
    epoch = this.epochs.record(state.tabId).epoch;
    if (!needsInputBaseline && hasRead && !results.some(entry => entry.error)) {
      if (covered && readObservation) {
        if (readObservation.continuity !== this.epochs.record(state.tabId).continuity) throw observerUnavailable();
        if (readObservation.epoch !== epoch) throw this.epochs.moved(state.tabId);
        this.baselines.set(state.tabId, readObservation);
        probeReadDiagnostic("baseline_set", { tabId: state.tabId, epoch: readObservation.epoch, continuity: readObservation.continuity });
      } else {
        this.baselines.delete(state.tabId);
        probeReadDiagnostic("baseline_deleted", { tabId: state.tabId, reason: readFailure, covered, readObserved: !!readObservation, epoch });
      }
    }
    if (needsInputBaseline && this.epochs.record(state.tabId).continuity !== baseline.continuity) throw observerUnavailable();
    if (needsInputBaseline && epoch !== state.plan.interaction_epoch) throw this.epochs.moved(state.tabId);
    await this.guard(state);
    state.navigationGuard?.check(state.navigationDispatched);
    const result = { tab: state.plan.tab, results, interaction_epoch: epoch, observer_available: covered, observer_continuity: this.epochs.record(state.tabId).continuity, connection_epoch: state.epoch };
    if (observerProblem) result.observer_problem = observerProblem;
    if (state.navigationSettled !== undefined) result.navigation_settled = state.navigationSettled;
    const cause = this.epochs.record(state.tabId).cause;
    if (cause) result.interaction_cause = cause;
    if (frameMappings) result.frame_mappings = frameMappings;
    if (errorPage) result.error_page = errorPage;
    if (state.download) result.download = state.download;
    if (state.downloadObservation) result.download_observation = state.downloadObservation;
    if (this.popupFlags.delete(state.tabId)) result.popup_activated_briefly = true;
    return result;
  }
}
