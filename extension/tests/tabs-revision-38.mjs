// The tabs.mjs of extension revision 38, unchanged but for the import path. It
// kept one Agent group. The record tests use it to write the storage records a
// Chrome with that revision holds, and to check what it makes of newer ones.
import { Refusal } from "../errors.mjs";

const STORAGE_KEY = "agentGroup";
// chrome.storage.session is cleared when the extension is reloaded, updated
// or disabled, so a copy of the group record also lives in storage.local.
// It lets a reloaded extension recognise the Agent group it made before.
const LOCAL_KEY = "agentGroupRecord";
const GROUP_TITLE = "Agent";
const GROUP_COLOR = "blue";
// Every tab handle minted during the current extension load, current or
// retired. storage.session outlives a worker restart, so a restarted worker
// never mints a handle an agent may still hold for a different tab.
const HANDLES_KEY = "agentHandles";
// The number of the current extension load, kept in storage.session. Chrome
// clears storage.session when the extension is reloaded, updated or disabled
// and when the browser restarts, so a worker that finds no number here is the
// first of a new load; a worker restart within a load finds it and reuses it.
const LOAD_KEY = "agentHandleLoad";
// The number the last load took, kept in storage.local, which outlives
// reloads. Each new load takes the next number.
const LOAD_COUNTER_KEY = "agentHandleLoads";
const HANDLE_ALPHABET = "abcdefghijklmnopqrstuvwxyz234567";
// Two base32 characters name the load, so the count wraps after 1024 loads.
const LOADS = 1024;
const HANDLE_SHAPE = /^t-[a-z2-7]{8}$/;

const validLoad = load => Number.isInteger(load) && load >= 0 && load < LOADS;
const loadPrefix = load => `t-${HANDLE_ALPHABET[load >> 5]}${HANDLE_ALPHABET[load & 31]}`;
// A handle whose load number or record cannot be stored is never minted: a
// handle without a durable record could later be minted again for another tab.
const handleStorageFailed = () => new Refusal("extension_error", "the extension could not record tab handles in Chrome storage; reload it in chrome://extensions");
export const isMember = (tab, group) => !!tab && !!group && tab.groupId === group.id && tab.windowId === group.windowId;
export const notInGroup = () => new Refusal("tab_not_in_agent_group", "hand the tab over using the extension");

export class AgentTabs {
  #group = null;

  constructor(chrome, onWithdraw = () => {}, onAdopt = async () => {}) {
    this.chrome = chrome;
    this.onWithdraw = onWithdraw;
    this.onAdopt = onAdopt;
    this.custodyGeneration = 0;
    this.membershipHintGeneration = 0;
    this.tabs = new Map();
    this.extensionCreated = new Set();
    this.creations = new Set();
    this.joining = new Set();
    this.adopting = new Map();
    this.browserStarted = false;
    this.readopted = false;
    this.issuedHandles = new Set();
    this.loading = null;
    this.issuedWrite = Promise.resolve();
    this.randomBytes = bytes => crypto.getRandomValues(bytes);
    this.ready = this.restore();
  }

  get group() { return this.#group; }
  set group(group) {
    if (this.#group !== group) this.custodyChanged();
    this.#group = group;
  }

  custodyChanged() { this.custodyGeneration++; }

  membershipHint() {
    // A Chrome event can overtake a group check. Do not count the check's
    // own comparison with recorded tabs as a newly delivered event.
    this.membershipHintGeneration++;
    this.custodyChanged();
  }

  // The handle prefix of the current extension load: `t-` and the load's
  // number as two base32 characters. The first call in a new load takes the
  // next number. A failed attempt is forgotten, so the next mint tries again.
  loadPrefix() {
    this.loading ??= this.establishLoad().catch(error => {
      this.loading = null;
      throw error;
    });
    return this.loading;
  }

  async establishLoad() {
    try {
      const current = (await this.chrome.storage.session.get(LOAD_KEY))[LOAD_KEY];
      if (validLoad(current)) return loadPrefix(current);
      const last = (await this.chrome.storage.local.get(LOAD_COUNTER_KEY))[LOAD_COUNTER_KEY];
      if (last !== undefined && !validLoad(last)) throw new Error("unreadable load counter");
      const load = last === undefined ? 0 : (last + 1) % LOADS;
      // storage.local is written first. If the worker stops between the two
      // writes, the next worker counts one load further; it can skip a
      // number but never use one twice.
      await this.chrome.storage.local.set({ [LOAD_COUNTER_KEY]: load });
      await this.chrome.storage.session.set({ [LOAD_KEY]: load });
      return loadPrefix(load);
    } catch {
      throw handleStorageFailed();
    }
  }

  // A short tab handle: the load prefix and six random base32 characters,
  // such as `t-bak3f9q2`. Handles are not secrets (status lists them); they
  // only must never name two tabs. Handles from different loads differ in
  // their prefix. Within a load, a draw that equals any handle minted in it,
  // current or retired, is drawn again. The handle is returned only after
  // storage.session records it, so a restarted worker can never mint it again.
  async mintHandle() {
    const prefix = await this.loadPrefix();
    // Handles of other loads cannot collide with this load's, so they are not
    // kept; the redraw set holds only this load's handles.
    for (const issued of this.issuedHandles) if (!issued.startsWith(prefix)) this.issuedHandles.delete(issued);
    let handle;
    do {
      // 256 is a multiple of 32, so each character is uniform.
      const bytes = this.randomBytes(new Uint8Array(6));
      handle = `${prefix}${Array.from(bytes, byte => HANDLE_ALPHABET[byte & 31]).join("")}`;
    } while (this.issuedHandles.has(handle));
    this.issuedHandles.add(handle);
    await this.recordIssued();
    return handle;
  }

  // Writes run one after another, and each writes the whole set as it is when
  // it runs, so a later write never drops a handle an earlier one recorded.
  async recordIssued() {
    const write = this.issuedWrite.catch(() => {}).then(() =>
      this.chrome.storage.session.set({ [HANDLES_KEY]: [...this.issuedHandles] }));
    this.issuedWrite = write;
    try { await write; } catch { throw handleStorageFailed(); }
  }

  remember(tabId, kind, handle) {
    const record = { handle, kind };
    this.tabs.set(tabId, record);
    this.custodyChanged();
    return record;
  }

  async restore() {
    // Taken here, on a worker's first start, so a new load counts itself even
    // before it mints. A failure is retried by the first mint, which refuses
    // if it fails again.
    const prefix = await this.loadPrefix().catch(() => null);
    const issued = (await this.chrome.storage.session.get(HANDLES_KEY))[HANDLES_KEY];
    for (const handle of Array.isArray(issued) ? issued : []) {
      if (typeof handle === "string") this.issuedHandles.add(handle);
    }
    const saved = (await this.chrome.storage.session.get(STORAGE_KEY))[STORAGE_KEY];
    // Only a session store that was never written means a fresh extension
    // load; an explicit null means this load already has no group.
    if (saved === undefined) return this.readopt();
    if (!saved) return;
    try {
      const group = await this.chrome.tabGroups.get(saved.id);
      if (group.windowId !== saved.windowId) return;
      this.group = { id: group.id, windowId: group.windowId };
      let minted = false;
      // Query by the recorded group id, never enumerate the person's other tabs.
      for (const tab of await this.chrome.tabs.query({ groupId: group.id })) {
        // A worker restart keeps each recorded tab's handle, since an agent
        // may hold it. Only a tab without one, such as a tab dragged in while
        // no worker ran, gets a new handle.
        let handle = saved.handles?.[tab.id];
        if (!this.reusable(handle, prefix)) {
          try { handle = await this.mintHandle(); minted = true; }
          catch {
            // Left out of custody; the next status tries to adopt it again
            // and reports the refusal.
            this.adoptionDecision(tab.id, "restore", "handle_unavailable");
            continue;
          }
        }
        this.issuedHandles.add(handle);
        this.remember(tab.id, saved.kinds?.[tab.id] ?? "handed", handle);
      }
      // Records the new handles, so the next restart keeps them too.
      if (minted) await this.save().catch(() => {});
    } catch {
      this.group = null;
    }
  }

  // Whether a stored handle may name a restored tab again: it has the current
  // shape, belongs to this load and names no other restored tab.
  reusable(handle, prefix) {
    return typeof handle === "string" && !!prefix && handle.startsWith(prefix) && HANDLE_SHAPE.test(handle)
      && ![...this.tabs.values()].some(record => record.handle === handle);
  }

  // Re-adopt, after an extension reload, the Agent group this extension made
  // before. Group, window and tab ids are unique only within one browser run,
  // so the record is accepted only if the group still has the recorded id,
  // window, title and colour, and still holds at least one tab the record
  // names. A browser start discards the record (see startedBrowser), because
  // ids restart and a person's own group could then match it by chance.
  // Handover survives the reload, claims do not: every current member
  // becomes an unclaimed handed tab with a new handle, including a tab the
  // person dragged in while the extension was down. A record that does not
  // match is deleted; the group it named is the person's and is left alone.
  async readopt() {
    const record = (await this.chrome.storage.local.get(LOCAL_KEY))[LOCAL_KEY];
    if (!record) return;
    let members = [];
    try {
      const group = await this.chrome.tabGroups.get(record.id);
      if (group.windowId === record.windowId && group.title === GROUP_TITLE && group.color === GROUP_COLOR) {
        members = await this.chrome.tabs.query({ groupId: record.id, windowId: record.windowId });
      }
    } catch { members = []; }
    const recorded = new Set(Array.isArray(record.members) ? record.members : []);
    if (this.browserStarted || !members.some(tab => recorded.has(tab.id))) {
      this.adoptionDecision("none", "reload", this.browserStarted ? "browser_started" : "record_mismatch");
      await this.chrome.storage.local.remove(LOCAL_KEY);
      return;
    }
    this.group = { id: record.id, windowId: record.windowId };
    this.readopted = true;
    for (const tab of members) {
      // Minted under the new load's prefix, so no handle an agent held before
      // the reload names a tab again.
      try { this.remember(tab.id, "handed", await this.mintHandle()); }
      catch {
        // Left out of custody; the next status tries to adopt it again and
        // reports the refusal.
        this.adoptionDecision(tab.id, "reload", "handle_unavailable");
      }
    }
    this.adoptionDecision("none", "reload", "readopted_group");
    await this.save();
  }

  // Called on chrome.runtime.onStartup. After a browser start the stored
  // record's ids may name a different group, so it is discarded, and a group
  // re-adopted from it in this worker before the event arrived is dropped
  // again without touching the group itself.
  async startedBrowser() {
    this.browserStarted = true;
    await this.ready;
    if (this.readopted) {
      this.readopted = false;
      for (const tabId of [...this.tabs.keys()]) this.withdraw(tabId);
      this.group = null;
      await this.save();
    }
    await this.chrome.storage.local.remove(LOCAL_KEY);
  }

  async save() {
    // Written on every membership change, so the stored record never names
    // a tab the person has taken back.
    const members = [...this.tabs.keys()];
    await Promise.all([
      this.chrome.storage.session.set({ [STORAGE_KEY]: this.group && {
        ...this.group,
        kinds: Object.fromEntries([...this.tabs].map(([id, tab]) => [id, tab.kind])),
        // Lets a restarted worker keep each tab's handle (see restore).
        handles: Object.fromEntries([...this.tabs].map(([id, tab]) => [id, tab.handle])),
      } }),
      this.group
        ? this.chrome.storage.local.set({ [LOCAL_KEY]: { ...this.group, members } })
        : this.chrome.storage.local.remove(LOCAL_KEY),
    ]);
  }

  async eligible(tabId, record = this.tabs.get(tabId)) {
    await this.ready;
    const group = this.group;
    if (!group || !record || this.tabs.get(tabId) !== record) throw notInGroup();
    let tab;
    try { tab = await this.chrome.tabs.get(tabId); } catch { /* Treat a closed tab as withdrawn from the Agent group. */ }
    // The lookup describes the record and group at its start, not a later
    // handover that happened to reuse the same Chrome tab id.
    if (this.tabs.get(tabId) !== record || this.group !== group) throw notInGroup();
    if (!isMember(tab, group)) {
      this.withdraw(tabId, record);
      throw notInGroup();
    }
    return tab;
  }

  withdraw(tabId, record = this.tabs.get(tabId)) {
    if (!record || this.tabs.get(tabId) !== record) return;
    this.tabs.delete(tabId);
    this.custodyChanged();
    this.onWithdraw(tabId, record);
    const saving = this.save();
    void saving.catch(() => {}); // Event listeners cannot await persistence.
    return saving;
  }

  async join(tabId, kind) {
    this.joining.add(tabId);
    try {
      // Its new handle must be checked against those restored from storage.
      await this.ready;
      return await this.joinTab(tabId, kind);
    } finally { this.joining.delete(tabId); }
  }

  async joinTab(tabId, kind) {
    const previous = this.tabs.get(tabId);
    // Minted first, so a tab whose handle cannot be recorded is never grouped.
    const handle = await this.mintHandle();
    const recordedGroup = this.group;
    if (recordedGroup) {
      try { await this.chrome.tabGroups.get(recordedGroup.id); }
      catch { if (this.group === recordedGroup) this.group = null; }
    }
    const joining = await this.chrome.tabs.get(tabId);
    if (this.tabs.get(tabId) !== previous) throw notInGroup();
    if (this.group && joining.windowId !== this.group.windowId) throw new Refusal("agent_group_other_window", "move the tab to the Agent group's window before handing it over");
    if (!this.group) {
      const id = await this.chrome.tabs.group({ tabIds: [tabId] });
      const group = await this.chrome.tabGroups.update(id, { title: GROUP_TITLE, color: GROUP_COLOR });
      this.group = { id, windowId: group.windowId };
    } else {
      await this.chrome.tabs.group({ groupId: this.group.id, tabIds: [tabId] });
    }
    if (this.tabs.get(tabId) !== previous) throw notInGroup();
    const record = this.remember(tabId, kind, handle);
    try {
      await this.save();
      await this.eligible(tabId, record);
    } catch (error) {
      // A failed open leaves the tab itself open, but not in extension custody.
      if (kind === "opened") this.withdraw(tabId, record);
      throw error;
    }
    return record;
  }

  adoptionDecision(tabId, source, decision) {
    // Log identities and fixed decisions only, never a tab's URL or title.
    console.info(`Agent group adoption: source=${source} tab=${tabId} group=${this.group?.id ?? "none"} decision=${decision}`);
  }

  async adoptMember(tabId, source = "tabs.onUpdated") {
    await this.ready;
    if (this.adopting.has(tabId)) return this.adopting.get(tabId);
    const task = this.adoptMemberNow(tabId, source);
    this.adopting.set(tabId, task);
    try { return await task; }
    finally { this.adopting.delete(tabId); }
  }

  async adoptMemberNow(tabId, source) {
    if (!this.group || this.tabs.has(tabId) || this.joining.has(tabId)) {
      this.adoptionDecision(tabId, source, !this.group ? "no_recorded_group" : this.joining.has(tabId) ? "owned_join_in_progress" : "already_recorded");
      return false;
    }
    const group = this.group;
    let tab;
    try { tab = await this.chrome.tabs.get(tabId); }
    catch { this.adoptionDecision(tabId, source, "tab_unavailable"); return false; }
    // Only the recorded group's identity conveys handover, never its title.
    // A delayed group event must not re-adopt a tab the person already removed.
    const member = () => this.group === group && !this.tabs.has(tabId) && !this.joining.has(tabId) && isMember(tab, group);
    if (!member()) {
      this.adoptionDecision(tabId, source, "membership_changed_or_recorded");
      return false;
    }
    let handle;
    try { handle = await this.mintHandle(); }
    catch (error) {
      this.adoptionDecision(tabId, source, error.reason);
      throw error;
    }
    // Checked again: custody may have changed while the handle was stored.
    if (!member()) {
      this.adoptionDecision(tabId, source, "membership_changed_or_recorded");
      return false;
    }
    const record = this.remember(tabId, "handed", handle);
    try {
      await this.save();
      await this.eligible(tabId, record);
      if (this.tabs.get(tabId) !== record) throw notInGroup();
      await this.onAdopt(tabId);
      await this.eligible(tabId, record);
      this.adoptionDecision(tabId, source, "adopted_handed");
      return true;
    } catch (error) {
      this.withdraw(tabId, record);
      this.adoptionDecision(tabId, source, error?.reason ?? "adoption_failed");
      throw error;
    }
  }

  async reconcile(source = "status") {
    await this.ready;
    const group = this.group;
    if (!group) return;
    const recorded = [...this.tabs];
    // Membership changes need not emit tabs.onUpdated with changeInfo.groupId.
    // Query only the recorded group so status discovers a drag-in even when no
    // event arrives, without enumerating the person's other tabs or groups.
    let members;
    try { members = await this.chrome.tabs.query({ groupId: group.id, windowId: group.windowId }); }
    catch (error) {
      this.adoptionDecision("none", source, "group_query_failed");
      throw error;
    }
    if (this.group !== group) return;
    const ids = new Set(members.map(tab => tab.id));
    for (const [tabId, record] of recorded) {
      if (this.tabs.get(tabId) === record && !ids.has(tabId) && !this.joining.has(tabId)) {
        this.adoptionDecision(tabId, source, "withdrawn_from_group");
        this.withdraw(tabId, record);
      }
    }
    for (const tab of members) {
      if (!this.tabs.has(tab.id) || this.adopting.has(tab.id)) await this.adoptMember(tab.id, source);
    }
  }

  async open({ url = "about:blank", opener_tab } = {}) {
    await this.ready;
    if (url !== "about:blank") {
      let parsed;
      try { parsed = new URL(url); } catch { throw new Refusal("invalid_navigation"); }
      if (!["http:", "https:"].includes(parsed.protocol)) throw new Refusal("invalid_navigation");
    }
    const options = { url, active: false };
    if (opener_tab) options.openerTabId = (await this.resolve(opener_tab)).tabId;
    if (this.group) options.windowId = this.group.windowId;
    let releaseCreation;
    const creating = new Promise(resolve => { releaseCreation = resolve; });
    this.creations.add(creating);
    let tab;
    try {
      tab = await this.chrome.tabs.create(options);
      this.extensionCreated.add(tab.id);
    } finally {
      releaseCreation();
      this.creations.delete(creating);
    }
    const record = await this.join(tab.id, "opened");
    return { tabId: tab.id, record, ...record };
  }

  async adoptPopup(tabId) {
    await this.ready;
    if (!this.group) throw new Refusal("tab_not_in_agent_group");
    // Script popups may start in a new window. Moving only that popup into the
    // recorded group is the narrowly scoped popup-disposition exception.
    this.joining.add(tabId);
    try {
      const previous = this.tabs.get(tabId);
      // Minted first, so a pop-up whose handle cannot be recorded is never grouped.
      const handle = await this.mintHandle();
      if (!this.group || this.tabs.get(tabId) !== previous) throw notInGroup();
      await this.chrome.tabs.group({ groupId: this.group.id, tabIds: [tabId] });
      if (this.tabs.get(tabId) !== previous) throw notInGroup();
      const record = this.remember(tabId, "opened", handle);
      await this.save();
      await this.eligible(tabId, record);
      return record;
    } finally { this.joining.delete(tabId); }
  }

  async toggle(tabId) {
    await this.ready;
    if (this.tabs.has(tabId)) {
      this.joining.add(tabId);
      try {
        this.withdraw(tabId);
        await this.chrome.tabs.ungroup(tabId);
      } finally { this.joining.delete(tabId); }
      return false;
    }
    await this.join(tabId, "handed");
    return true;
  }

  async resolve(handle) {
    const pair = [...this.tabs].find(([, tab]) => tab.handle === handle);
    if (!pair) throw new Refusal("unknown_tab", "use status to get an eligible tab handle");
    const [tabId, record] = pair;
    await this.eligible(tabId, record);
    if (this.tabs.get(tabId) !== record || record.handle !== handle) throw notInGroup();
    return { tabId, record, ...record };
  }

  // Each eligible member, checked once here: its handle, its kind and, for
  // this extension's own use only, its Chrome tab id. The id never leaves the
  // extension; a later action that names a handle checks membership again.
  async list() {
    await this.ready;
    await this.reconcile();
    const result = [];
    for (const [tabId, record] of [...this.tabs]) {
      try {
        await this.eligible(tabId, record);
        result.push({ tab: record.handle, kind: record.kind, tabId });
      } catch { /* Withdrawn tabs must not contribute even a handle. */ }
    }
    return result.filter(({ tabId, tab }) => this.tabs.get(tabId)?.handle === tab);
  }
}
