import { AgentGroups, recordedGroups } from "./agent-groups.mjs";
import { bounded, Refusal } from "./errors.mjs";
import { webOrigin } from "./navigation-guard.mjs";

// The record of all groups, although the names are singular.
const STORAGE_KEY = "agentGroup";
// chrome.storage.session is cleared when the extension is reloaded, updated
// or disabled, so a copy of the group record also lives in storage.local.
// It lets a reloaded extension recognise the Agent groups it made before.
const LOCAL_KEY = "agentGroupRecord";
export const GROUP_TITLE = "Fonso";
export const GROUP_COLOR = "blue";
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
const handleStorageFailed = () => new Refusal("extension_error", "The Alfonso extension could not record tab handles in Chrome storage. Ask the person to reload it in chrome://extensions, then call status.");
export const notInGroup = () => new Refusal("tab_not_in_agent_group");

export class AgentTabs {
  constructor(chrome, onWithdraw = () => {}, onAdopt = async () => {}, onReplace = onWithdraw) {
    this.chrome = chrome;
    this.onWithdraw = onWithdraw;
    this.onAdopt = onAdopt;
    this.onReplace = onReplace;
    this.custodyGeneration = 0;
    this.membershipHintGeneration = 0;
    this.groups = new AgentGroups(() => this.custodyChanged());
    this.tabs = new Map();
    this.extensionCreated = new Set();
    this.creations = new Set();
    this.joining = new Set();
    this.adopting = new Map();
    this.rechecking = new Map();
    this.creatingGroup = new Map();
    this.browserStarted = false;
    this.readopted = [];
    this.issuedHandles = new Set();
    this.loading = null;
    this.issuedWrite = Promise.resolve();
    this.randomBytes = bytes => crypto.getRandomValues(bytes);
    this.ready = this.restore();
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

  remember(tabId, kind, handle, groupId, demoGroup) {
    const record = { handle, kind, groupId, ...(demoGroup && { demoGroup }) };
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
    let changed = false;
    for (const recorded of recordedGroups(saved)) {
      let live, members;
      try {
        live = await this.chrome.tabGroups.get(recorded.id);
        // Query by the recorded group id, never enumerate the person's other tabs.
        members = await this.chrome.tabs.query({ groupId: recorded.id });
      } catch { changed = true; continue; }
      const group = this.groups.add(recorded);
      // storage.session lasts no longer than Chrome's ids, so the id still
      // names our group even if the person moved it while no worker ran.
      if (this.groups.follow(group, live.windowId)) changed = true;
      for (const tab of members) {
        // A worker restart keeps each recorded tab's handle, since an agent
        // may hold it. Only a tab without one, such as a tab dragged in while
        // no worker ran, gets a new handle.
        let handle = saved.handles?.[tab.id];
        if (!this.reusable(handle, prefix)) {
          try { handle = await this.mintHandle(); changed = true; }
          catch {
            // Left out of custody; the next status tries to adopt it again
            // and reports the refusal.
            this.adoptionDecision(tab.id, "restore", "handle_unavailable", group);
            continue;
          }
        }
        this.issuedHandles.add(handle);
        this.remember(tab.id, saved.kinds?.[tab.id] ?? "handed", handle, group.id);
      }
    }
    // Records the new handles, so the next restart keeps them too.
    if (changed) await this.save().catch(() => {});
  }

  // Whether a stored handle may name a restored tab again: it has the current
  // shape, belongs to this load and names no other restored tab.
  reusable(handle, prefix) {
    return typeof handle === "string" && !!prefix && handle.startsWith(prefix) && HANDLE_SHAPE.test(handle)
      && ![...this.tabs.values()].some(record => record.handle === handle);
  }

  // Re-adopt, after an extension reload, the Agent groups this extension made
  // before. Group, window and tab ids are unique only within one browser run,
  // so a recorded group is accepted only if it still has the recorded id,
  // window, title and colour, and still holds at least one tab the record
  // names. A browser start discards the record (see startedBrowser), because
  // ids restart and a person's own group could then match it by chance.
  // Handover survives the reload, claims do not: every current member
  // becomes an unclaimed handed tab with a new handle, including a tab the
  // person dragged in while the extension was down. A recorded group that does
  // not match is dropped from the record; it is the person's and left alone.
  async readopt() {
    const record = (await this.chrome.storage.local.get(LOCAL_KEY))[LOCAL_KEY];
    if (!record) return;
    const matches = [];
    for (const recorded of recordedGroups(record)) {
      let members = [];
      try {
        const live = await this.chrome.tabGroups.get(recorded.id);
        if (live.windowId === recorded.windowId && live.title === GROUP_TITLE && live.color === GROUP_COLOR) {
          members = await this.chrome.tabs.query({ groupId: recorded.id, windowId: recorded.windowId });
        }
      } catch { members = []; }
      const known = new Set(recorded.members);
      if (members.some(tab => known.has(tab.id))) matches.push({ recorded, members });
      else this.adoptionDecision("none", "reload", "record_mismatch", recorded);
    }
    if (this.browserStarted || !matches.length) {
      if (this.browserStarted) this.adoptionDecision("none", "reload", "browser_started");
      await this.chrome.storage.local.remove(LOCAL_KEY);
      return;
    }
    for (const { recorded, members } of matches) {
      const group = this.groups.add(recorded);
      this.readopted.push(group);
      for (const tab of members) {
        // Minted under the new load's prefix, so no handle an agent held before
        // the reload names a tab again.
        try { this.remember(tab.id, "handed", await this.mintHandle(), group.id); }
        catch {
          // Left out of custody; the next status tries to adopt it again and
          // reports the refusal.
          this.adoptionDecision(tab.id, "reload", "handle_unavailable", group);
        }
      }
      this.adoptionDecision("none", "reload", "readopted_group", group);
    }
    await this.save();
  }

  // Called on chrome.runtime.onStartup. After a browser start the stored
  // record's ids may name different groups, so it is discarded, and a group
  // re-adopted from it in this worker before the event arrived is dropped
  // again and its tabs are left where they are. A group made since then is ours.
  async startedBrowser() {
    this.browserStarted = true;
    await this.ready;
    for (const group of this.readopted) {
      this.groups.forget(group);
      for (const [tabId, record] of [...this.tabs]) if (record.groupId === group.id) this.withdraw(tabId, record);
    }
    this.readopted = [];
    // Replaces the stored record with what is left, or removes it.
    await this.save();
  }

  async save() {
    // Written on every membership change, so the stored record never names
    // a tab the person has taken back.
    const record = this.groups.record();
    const tabs = [...this.tabs].filter(([, tab]) => !tab.demoGroup);
    const membersOf = group => tabs.filter(([, tab]) => tab.groupId === group.id).map(([id]) => id);
    await Promise.all([
      this.chrome.storage.session.set({ [STORAGE_KEY]: record.groups.length ? {
        ...record,
        kinds: Object.fromEntries(tabs.map(([id, tab]) => [id, tab.kind])),
        // Lets a restarted worker keep each tab's handle (see restore).
        handles: Object.fromEntries(tabs.map(([id, tab]) => [id, tab.handle])),
      } : null }),
      record.groups.length
        ? this.chrome.storage.local.set({ [LOCAL_KEY]: this.groups.record(group => ({ members: membersOf(group) })) })
        : this.chrome.storage.local.remove(LOCAL_KEY),
    ]);
  }

  // The person did something with this group. Stored, so that a restarted
  // worker still knows which of two groups in one window came last.
  touched(group) {
    this.groups.touch(group);
    this.saveLater();
  }

  // An agent worked in this group. Stored only when another group was used last,
  // so that a restarted worker still knows it without a write for every action.
  used(group) {
    if (!group) return;
    const latest = this.groups.latest();
    this.groups.use(group);
    if (group !== latest) this.saveLater();
  }

  saveLater() { void this.save().catch(() => {}); } // Event listeners cannot await persistence.

  // Checked before every action on a tab: Chrome must report it in one of the
  // recorded groups now. While an event about the tab is still being looked
  // into, an answer Chrome gave before that event is not good enough.
  async eligible(tabId, record = this.tabs.get(tabId)) {
    await this.ready;
    for (;;) {
      const tab = await this.lookUp(tabId, record);
      const recheck = this.rechecking.get(tabId);
      if (!recheck) return tab;
      await recheck;
    }
  }

  async lookUp(tabId, record) {
    if (!record || this.tabs.get(tabId) !== record) throw notInGroup();
    let tab;
    try { tab = await this.chrome.tabs.get(tabId); } catch { /* Treat a closed tab as withdrawn from the Agent groups. */ }
    // The lookup describes the record at its start, not a later handover that
    // happened to reuse the same Chrome tab id.
    if (this.tabs.get(tabId) !== record) throw notInGroup();
    const group = this.groups.of(tab);
    if (!group || (group.demoTab !== undefined || record.demoGroup) && group !== record.demoGroup) {
      this.withdraw(tabId, record);
      throw notInGroup();
    }
    const moved = this.groups.follow(group, tab.windowId);
    if (moved || record.groupId !== group.id) {
      if (record.groupId !== group.id) this.groups.touch(group);
      record.groupId = group.id;
      this.custodyChanged();
      this.saveLater();
    }
    return tab;
  }

  // Decides about a recorded tab after an event. An event says what happened,
  // not what is: a tab moved from one recorded group to another is first
  // reported in no group, and is then still handed over. So ask Chrome where
  // the tab is, and withdraw it only if that is outside every recorded group.
  recheck(tabId, source, onWithdrawn) {
    const check = (async () => {
      await this.ready.catch(() => {}); // eligible() reports a failed restore.
      const record = this.tabs.get(tabId);
      if (!record) return;
      const group = this.groups.get(record.groupId);
      try { await this.lookUp(tabId, record); }
      catch {
        if (this.tabs.get(tabId) === record) return;
        this.adoptionDecision(tabId, source, "withdrawn_from_group", group);
        onWithdrawn?.(group);
      }
    })().finally(() => { if (this.rechecking.get(tabId) === check) this.rechecking.delete(tabId); });
    this.rechecking.set(tabId, check);
    return check;
  }

  // Asks Chrome whether a recorded group still exists and in which window.
  async refreshGroup(group) {
    let live;
    try { live = await this.chrome.tabGroups.get(group.id); } catch { /* Chrome no longer has the group. */ }
    if (!this.groups.keeps(group)) return;
    if (live) {
      if (this.groups.follow(group, live.windowId)) this.saveLater();
      return;
    }
    this.groups.forget(group);
    this.saveLater();
    // Its tabs may have moved to another recorded group, which emptied this one.
    await this.recheckMembers(group, "tabGroups.get");
  }

  recheckMembers(group, source) {
    return Promise.all([...this.tabs].filter(([, record]) => record.groupId === group.id)
      .map(([tabId]) => this.recheck(tabId, source)));
  }

  async refreshGroups() {
    await this.ready;
    await Promise.all([...this.groups].map(group => this.refreshGroup(group)));
  }

  // Chrome reported that a group was removed, which is also how it reports a
  // group the person moved to another window.
  async groupRemoved(group) {
    await Promise.all([this.recheckMembers(group, "tabGroups.onRemoved"), this.refreshGroup(group)]);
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

  // Chrome gave the tab `removedId` the id `addedId`. It does that when it
  // discards a background tab to save memory (seen in Chrome 158 and 159), and
  // did it for prerendered pages. For the person it is still the same tab, so
  // the record keeps its kind and handle under the new id. The event is not
  // trusted alone: recheck asks Chrome whether the new id is in a recorded
  // group, eligible() waits for that answer, and a tab that isn't is withdrawn.
  //
  // Chrome may report the new id's group first, and the tab is then adopted as
  // one the person handed over. That record gives way, unless a route has
  // claimed it: `claimed` says so, and then this returns false.
  replace(addedId, removedId, claimed, source) {
    const record = this.tabs.get(removedId);
    if (!record || addedId === removedId || claimed(addedId)) return false;
    // A new object, so an action or check holding the old one sees its tab gone.
    const moved = { ...record };
    if (moved.demoGroup) moved.demoGroup.demoTab = addedId;
    this.tabs.delete(removedId);
    this.tabs.set(addedId, moved);
    this.custodyChanged();
    this.onReplace(removedId, record, addedId);
    this.saveLater();
    void this.recheck(addedId, source).then(async () => {
      if (this.tabs.get(addedId) !== moved) return;
      this.adoptionDecision(addedId, source, "replaced_keeps_handle");
      await this.onAdopt(addedId);
    }).catch(() => {}); // The next read installs the observer again and reports a failure.
    return true;
  }

  async join(tabId, kind, preferred) {
    this.joining.add(tabId);
    try {
      // Its new handle must be checked against those restored from storage.
      await this.ready;
      return await this.joinTab(tabId, kind, preferred);
    } finally { this.joining.delete(tabId); }
  }

  async joinTab(tabId, kind, preferred) {
    await this.rechecking.get(tabId);
    const previous = this.tabs.get(tabId);
    // Minted first, so a tab whose handle cannot be recorded is never grouped.
    const handle = await this.mintHandle();
    const unchanged = () => { if (this.tabs.get(tabId) !== previous) throw notInGroup(); };
    const group = await this.place(tabId, unchanged, preferred);
    unchanged();
    const record = this.remember(tabId, kind, handle, group.id);
    if (kind === "handed") this.groups.touch(group);
    else this.groups.use(group);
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

  // The demo gets a fresh group and an in-memory handle that never enters the
  // native service's inventory or either copy of the group record.
  async joinDemo(tabId, check, assertRunning) {
    this.joining.add(tabId);
    try {
      await this.ready;
      const tab = await this.chrome.tabs.get(tabId);
      await check(tab);
      const current = await this.chrome.tabs.get(tabId);
      assertRunning();
      if (this.tabs.has(tabId) || current.groupId !== -1 || current.url !== tab.url || current.pendingUrl) throw notInGroup();
      const group = await this.createGroup(tabId, current.windowId, tabId);
      return this.remember(tabId, "handed", "demo-tab", group.id, group);
    } finally { this.joining.delete(tabId); }
  }

  // Puts a tab into the Agent group of the window it is in and returns that
  // group, making one if the window has none. The tab never changes windows:
  // Chrome would move it to the window of any other group it is added to.
  async place(tabId, unchanged, preferred) {
    for (;;) {
      await this.refreshGroups();
      const tab = await this.chrome.tabs.get(tabId);
      unchanged();
      const inThisWindow = group => this.groups.keeps(group) && group.demoTab === undefined && group.windowId === tab.windowId;
      const group = [this.groups.of(tab), preferred, this.groups.inWindow(tab.windowId)].find(inThisWindow);
      if (group) {
        await this.chrome.tabs.group({ groupId: group.id, tabIds: [tabId] });
        return group;
      }
      const creating = this.creatingGroup.get(tab.windowId);
      if (creating) {
        // Another tab of this window is making the group; join that one.
        await creating.catch(() => {});
        continue;
      }
      const created = this.createGroup(tabId, tab.windowId);
      this.creatingGroup.set(tab.windowId, created);
      try { return await created; }
      finally { this.creatingGroup.delete(tab.windowId); }
    }
  }

  async createGroup(tabId, windowId, demoTab) {
    // Without a window id Chrome makes the group in its current window and
    // moves the tab there.
    const id = await this.chrome.tabs.group({ tabIds: [tabId], createProperties: { windowId } });
    try {
      const group = await this.chrome.tabGroups.update(id, { title: GROUP_TITLE, color: GROUP_COLOR });
      return this.groups.add({ id, windowId: group.windowId, demoTab });
    } catch (error) {
      if (demoTab !== undefined && (await this.chrome.tabs.get(tabId).catch(() => null))?.groupId === id) {
        await this.chrome.tabs.ungroup(tabId);
      }
      throw error;
    }
  }

  adoptionDecision(tabId, source, decision, group = this.groups.get(this.tabs.get(tabId)?.groupId)) {
    // Log identities and fixed decisions only, never a tab's URL or title.
    console.info(`Fonso group adoption: source=${source} tab=${tabId} group=${group?.id ?? "none"} decision=${decision}`);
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
    if (!this.groups.size || this.tabs.has(tabId) || this.joining.has(tabId)) {
      this.adoptionDecision(tabId, source, !this.groups.size ? "no_recorded_group" : this.joining.has(tabId) ? "owned_join_in_progress" : "already_recorded");
      return false;
    }
    let tab;
    try { tab = await this.chrome.tabs.get(tabId); }
    catch { this.adoptionDecision(tabId, source, "tab_unavailable"); return false; }
    // Only a recorded group's identity conveys handover, never its title.
    // A delayed group event must not re-adopt a tab the person already removed.
    const group = this.groups.of(tab);
    const member = () => this.groups.keeps(group) && group.demoTab === undefined && !this.tabs.has(tabId) && !this.joining.has(tabId);
    if (!member()) {
      this.adoptionDecision(tabId, source, "membership_changed_or_recorded", group);
      return false;
    }
    let handle;
    try { handle = await this.mintHandle(); }
    catch (error) {
      this.adoptionDecision(tabId, source, error.reason, group);
      throw error;
    }
    // Checked again: custody may have changed while the handle was stored.
    if (!member()) {
      this.adoptionDecision(tabId, source, "membership_changed_or_recorded", group);
      return false;
    }
    const record = this.remember(tabId, "handed", handle, group.id);
    this.groups.touch(group);
    try {
      await this.save();
      await this.eligible(tabId, record);
      if (this.tabs.get(tabId) !== record) throw notInGroup();
      await this.onAdopt(tabId);
      await this.eligible(tabId, record);
      this.adoptionDecision(tabId, source, "adopted_handed");
      return true;
    } catch (error) {
      if (this.tabs.has(tabId) && this.tabs.get(tabId) !== record) {
        this.adoptionDecision(tabId, source, "membership_changed_or_recorded", group);
        return false;
      }
      this.withdraw(tabId, record);
      this.adoptionDecision(tabId, source, error?.reason ?? "adoption_failed", group);
      throw error;
    }
  }

  async reconcile(source = "status") {
    await this.ready;
    if (!this.groups.size) return;
    const recorded = [...this.tabs];
    await this.refreshGroups();
    // Membership changes need not emit tabs.onUpdated with changeInfo.groupId.
    // Query only the recorded groups so status discovers a drag-in even when no
    // event arrives, without enumerating the person's other tabs or groups.
    let members;
    try {
      members = (await Promise.all([...this.groups].map(group =>
        this.chrome.tabs.query({ groupId: group.id, windowId: group.windowId })))).flat();
    } catch (error) {
      this.adoptionDecision("none", source, "group_query_failed");
      throw error;
    }
    const ids = new Set(members.map(tab => tab.id));
    // The queries describe different moments, so a tab moving between two
    // recorded groups can be in neither answer. Ask for that tab before deciding.
    await Promise.all(recorded.filter(([tabId, record]) => this.tabs.get(tabId) === record && !ids.has(tabId) && !this.joining.has(tabId))
      .map(([tabId]) => this.recheck(tabId, source)));
    for (const tab of members) {
      if (!this.tabs.has(tab.id) || this.adopting.has(tab.id)) await this.adoptMember(tab.id, source);
    }
  }

  // Where a new tab without an opener goes: beside the tab this session used
  // last, else into the group used last by anyone.
  async groupForOpen(lastTabId) {
    const record = this.tabs.get(lastTabId);
    if (record) {
      try {
        await this.eligible(lastTabId, record);
        return this.groups.get(record.groupId);
      } catch { /* That tab has left; use the group used last. */ }
    }
    await this.refreshGroups();
    return this.groups.latest();
  }

  async open({ url = "about:blank", opener_tab } = {}, lastTabId) {
    await this.ready;
    if (url !== "about:blank") {
      let parsed;
      try { parsed = new URL(url); } catch { throw new Refusal("invalid_navigation"); }
      if (!["http:", "https:"].includes(parsed.protocol)) throw new Refusal("invalid_navigation");
    }
    const options = { url, active: false };
    let group;
    if (opener_tab) {
      const { tabId, record } = await this.resolve(opener_tab);
      options.openerTabId = tabId;
      group = this.groups.get(record.groupId);
    } else group = await this.groupForOpen(lastTabId);
    if (group) options.windowId = group.windowId;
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
    let record;
    try { record = await this.join(tab.id, "opened", group); }
    catch (error) {
      // Chrome keeps the tab, although nobody can use it here.
      error.openedTabId = tab.id;
      // If it closed before Chrome confirmed its creation, the event about that
      // came before there was anything to forget.
      void this.chrome.tabs.get(tab.id).catch(() => this.forgetCreated(tab.id));
      throw error;
    }
    return { tabId: tab.id, record, ...record };
  }

  // Chrome never uses a closed or replaced tab's id again, so no pop-up event
  // about it can need the mark. Until then the mark stays: Chrome can report one
  // new tab in two events, in either order.
  forgetCreated(tabId) { this.extensionCreated.delete(tabId); }

  async adoptPopup(tabId, openerTabId) {
    await this.ready;
    if (!this.groups.size) throw new Refusal("tab_not_in_agent_group");
    // Script popups may start in a new window. Moving only that popup into its
    // opener's group is the narrowly scoped popup-disposition exception.
    this.joining.add(tabId);
    try {
      const previous = this.tabs.get(tabId);
      // Minted first, so a pop-up whose handle cannot be recorded is never grouped.
      const handle = await this.mintHandle();
      const opener = this.tabs.get(openerTabId);
      await this.eligible(openerTabId, opener);
      const group = this.groups.get(opener.groupId);
      if (!group || this.tabs.get(tabId) !== previous) throw notInGroup();
      await this.chrome.tabs.group({ groupId: group.id, tabIds: [tabId] });
      if (this.tabs.get(tabId) !== previous) throw notInGroup();
      const record = this.remember(tabId, "opened", handle, group.id);
      this.groups.use(group);
      await this.save();
      await this.eligible(tabId, record);
      return record;
    } finally { this.joining.delete(tabId); }
  }

  async toggle(tabId) {
    await this.ready;
    await this.rechecking.get(tabId);
    if (this.tabs.has(tabId)) {
      this.joining.add(tabId);
      try {
        this.groups.touch(this.groups.get(this.tabs.get(tabId).groupId));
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
    if (!pair) throw new Refusal("unknown_tab");
    const [tabId, record] = pair;
    await this.eligible(tabId, record);
    if (this.tabs.get(tabId) !== record || record.handle !== handle) throw notInGroup();
    return { tabId, record, ...record };
  }

  // The host of a tab's page, with a port that isn't the scheme's default. It
  // is null for a page without a host and undefined if that can't be told. The
  // rest of the address can hold private data, so it goes no further than here.
  async siteOf({ id, url }) {
    if (url) return webOrigin(url)?.host ?? null;
    // Without the "tabs" permission Chrome leaves the address out for a blank
    // page or one of its own, and for a site the person closed to this extension.
    // Only the frame list tells these apart, and it must not name that site.
    let frames;
    try { frames = await bounded(this.chrome.webNavigation.getAllFrames({ tabId: id }), "dispatch"); }
    catch { return undefined; }
    const page = frames?.find(frame => frame.frameId === 0)?.url;
    return page && !webOrigin(page) ? null : undefined;
  }

  // Each eligible member, checked once here: its handle, its kind, its site and,
  // for this extension's own use only, its Chrome tab id. The id never leaves the
  // extension; a later action that names a handle checks membership again.
  async list() {
    await this.ready;
    await this.reconcile();
    const result = [];
    for (const [tabId, record] of [...this.tabs]) {
      try {
        const tab = await this.eligible(tabId, record);
        result.push({ tab: record.handle, kind: record.kind, tabId, site: await this.siteOf(tab) });
      } catch { /* Withdrawn tabs must not contribute even a handle. */ }
    }
    return result.filter(({ tabId, tab }) => this.tabs.get(tabId)?.handle === tab);
  }
}
