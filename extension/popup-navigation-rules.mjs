import { Refusal } from "./errors.mjs";
import { domainAllow, EXACT_GRANT_PRIORITY, exceedsPublicRuleLabel, publicSiteRules } from "./dnr-grants.mjs";
import { navigationMatcher, policyLevel } from "./navigation-guard.mjs";

const unavailable = () => new Refusal("cdp_error", "The Alfonso extension couldn't set up the rules that keep an action on approved sites. Take a snapshot before you decide what to do. If this happens again, ask the person to reload the Alfonso extension in chrome://extensions.");
export const navigationGuardBusy = () => new Refusal("navigation_guard_busy",
  "The rules that keep the previous action on approved sites are still active. Wait a few seconds, then take a snapshot before you act again.");

// Chrome's transient user activation can open a popup after the tab settles.
const USER_ACTIVATION_MS = 5000;
const RULE_REMOVAL_RETRY_MS = 250;
const noGroups = () => [];

function dnrHost(host) {
  const key = host.replace(/\.$/, "");
  // URL supplies canonical IP literals, but accepts non-DNS domain names.
  // An empty or invalid key cannot protect a document's requests.
  if (/^\[[a-f0-9:]+\]$/.test(key) && new URL(`http://${key}`).hostname === key) return key;
  if (key.length > 253 || key.split(".").some(label => !/^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(label))) {
    throw unavailable();
  }
  return key;
}

function webOrigin(value) {
  try {
    const origin = new URL(value).origin;
    if (/^https?:\/\//.test(origin)) return origin;
  } catch { /* A non-web frame has no HTTP(S) host to add. */ }
  return null;
}

function webHost(value) {
  const origin = webOrigin(value);
  return origin && dnrHost(new URL(origin).hostname);
}

function exactOrigins(origins) {
  // URL parsing alone does not reject every Chrome URL-filter operator. An origin
  // containing one cannot be interpolated as an exact match.
  return [...new Set(origins)].filter(origin => !/[|*^]/.test(origin) && webOrigin(origin) === origin);
}

const PAGE_LOAD_METHODS = ["get", "head"];

// A popup has no debugger to read its request's method, so the rules must
// apply the same split: GET and HEAD follow the policy's load level, every
// other method its action level.
function methodCondition(load, action) {
  if (load && action) return {};
  return load ? { requestMethods: PAGE_LOAD_METHODS } : { excludedRequestMethods: PAGE_LOAD_METHODS };
}

function byMethod(load, action) {
  return [...new Set([...load, ...action])].map(value => [value, methodCondition(load.includes(value), action.includes(value))]);
}

function dnrCondition(condition) {
  // Chrome's domain matcher can strip the DNS root dot from observed hosts,
  // but not from the rule keys. Keep the exact URL filter and grants unchanged.
  for (const key of ["initiatorDomains", "requestDomains", "excludedInitiatorDomains", "excludedRequestDomains"]) {
    if (condition[key]) condition[key] = [...new Set(condition[key].map(dnrHost))];
  }
  return condition;
}

function openedFrom(tab, rootId, byId) {
  const visited = new Set();
  for (let opener = tab.openerTabId; byId.has(opener) && !visited.has(opener); opener = byId.get(opener).openerTabId) {
    if (opener === rootId) return true;
    visited.add(opener);
  }
  return false;
}

export class PopupNavigationRules {
  constructor(chrome, activationMs = USER_ACTIVATION_MS, observeMembers) {
    this.chrome = chrome;
    this.api = chrome.declarativeNetRequest;
    this.activationMs = activationMs;
    this.observeMembers = observeMembers;
    // Session rules can outlive a service worker that Chrome stops. Nothing
    // else in this extension uses them; clear them before a guarded plan arms.
    this.ready = Promise.resolve().then(async () => {
      const stale = await this.api.getSessionRules();
      if (stale.length) await this.api.updateSessionRules({ removeRuleIds: stale.map(rule => rule.id) });
    });
    this.ready.catch(() => {});
  }

  // `groupIds` returns the ids of all recorded Agent groups at the moment it is
  // called: the person can add a group while the rules of an action are in force.
  async inventory(tabId, groupIds = noGroups) {
    const ids = groupIds();
    const inGroup = tab => ids.includes(tab.groupId);
    const [tabs, frames] = await Promise.all([
      this.chrome.tabs.query({}).then(tabs => {
        // Even a sample that only rejects reuse can observe a custody break.
        if (ids.length) this.observeMembers?.(tabs.filter(inGroup));
        return tabs;
      }),
      this.chrome.webNavigation.getAllFrames({ tabId }),
    ]);
    if (!tabs.some(tab => tab.id === tabId) || !tabs.every(tab => Number.isSafeInteger(tab.id))
        || !frames?.some(frame => frame.frameId === 0 && typeof frame.url === "string")) throw unavailable();
    const key = JSON.stringify([
      [...tabs].sort((a, b) => a.id - b.id).map(tab => [tab.id, tab.openerTabId, inGroup(tab)]),
      [...frames].sort((a, b) => a.frameId - b.frameId).map(frame => [frame.frameId, frame.parentFrameId, frame.documentId, frame.url]),
    ]);
    return { tabs, frames, key, inGroup };
  }

  async reserve(tabId, policy, wait = async () => { throw navigationGuardBusy(); }, groupIds = noGroups) {
    // Settle timing doesn't change the restriction applied to requests. Sort
    // the grants so an equivalent plan does not wait behind its own rules.
    const key = JSON.stringify([tabId, ...["load", "action"].map(name => policyLevel(policy, name)).flatMap(level => [
      exactOrigins(level.origins).sort(), [...new Set(level.domains)].sort(), !!level.public_sites,
    ]), policy.public_sites?.rules, [...new Set(policy.public_sites?.excluded_suffixes)].sort()]);
    while (this.active) {
      const current = this.active;
      if (current.key === key && !current.leased && !current.closed && !current.failed) {
        if (current.writing) {
          await wait(current.writing.catch(() => {}));
          continue;
        }
        const inventory = await this.inventory(tabId, groupIds);
        // Chrome may start a rule update while the reuse inventory is being read.
        if (this.active !== current || current.leased || current.closed || current.failed || current.writing) continue;
        if (current.inventoryKey === inventory.key) {
          current.leased = true;
          clearTimeout(current.expiry);
          return current;
        }
      }
      await wait(current.changed.promise);
    }
    const scope = new Scope(this, tabId, policy, key, groupIds);
    this.active = scope;
    return scope;
  }
}

class Scope {
  constructor(owner, tabId, policy, key, groupIds) {
    this.owner = owner;
    this.tabId = tabId;
    this.key = key;
    this.groupIds = groupIds;
    this.popupTabs = new Set();
    this.leased = true;
    this.changed = Promise.withResolvers();
    this.until = 0;
    const { load, action } = policy;
    this.origins = byMethod(exactOrigins(load.origins), exactOrigins(action.origins));
    this.domains = byMethod(load.domains, action.domains);
    this.publicSites = (load.public_sites || action.public_sites) && policy.public_sites;
    this.publicMethods = methodCondition(load.public_sites, action.public_sites);
    this.levels = ["load", "action"].map(name => policyLevel(policy, name));
    // A granted popup can immediately initiate a new navigation without a
    // debugger attached to its tab. Guard its host before the opener can run.
    this.hosts = new Set([...this.origins.map(([origin]) => webHost(origin)), ...this.domains.map(([domain]) => dnrHost(domain))]);
    this.ids = [];
    this.pending = owner.ready;
  }

  // The rules cover popups of popups too, also after the plan has ended.
  notePopup(openerTabId, tabId) {
    if (openerTabId === this.tabId || this.popupTabs.has(openerTabId)) this.popupTabs.add(tabId);
  }

  // Whether these rules can have blocked a page load of `url` in `tabId`.
  // Other tabs in the Agent groups are covered as well, but a block there is
  // not about this action. Chrome doesn't name the request's method, so only
  // a site approved for every method is ruled out.
  couldBlock(tabId, url) {
    if (tabId !== this.tabId && !this.popupTabs.has(tabId)) return false;
    const origin = webOrigin(url);
    return !!origin && !this.levels.every(level => this.allows(level, new URL(origin)));
  }

  // Whether the installed rules let every request of one level through to
  // `site`. They match named sites exactly, but stop a public site with a long
  // host label that the approval itself covers.
  allows(level, site) {
    return navigationMatcher({ ...level, public_sites: undefined })(site)
      || !exceedsPublicRuleLabel(site.hostname) && navigationMatcher(level)(site);
  }

  enqueue(work) {
    const write = this.pending.then(async () => {
      if (!this.closed) await work();
    }).catch(() => { this.failed = true; throw unavailable(); }).finally(() => {
      if (this.writing === write) this.writing = null;
    });
    return this.pending = this.writing = write;
  }

  async installInventory({ tabs, frames, key, inGroup }) {
    const groupMembers = new Set(tabs.filter(inGroup).map(tab => tab.id));
    const byId = new Map(tabs.map(tab => [tab.id, tab]));
    for (const tab of tabs) if (openedFrom(tab, this.tabId, byId)) this.popupTabs.add(tab.id);
    // The opener can still hold a WindowProxy for its earlier popups. Exempt
    // only pre-existing tabs outside that tree and the Agent groups.
    const excludedTabIds = tabs.filter(tab => tab.id !== this.tabId && !this.popupTabs.has(tab.id)
      && !inGroup(tab)).map(tab => tab.id);
    for (const frame of frames) {
      const host = webHost(frame.url);
      if (host) this.hosts.add(host);
    }
    await this.update(excludedTabIds);
    // Lease reuse and membership checks must describe rules Chrome confirmed.
    this.inventoryKey = key;
    this.groupMembers = groupMembers;
    this.excludedTabIds = excludedTabIds;
  }

  arm() {
    if (this.closed || this.failed) return Promise.reject(unavailable());
    if (this.arming) return this.pending;
    return this.arming = this.enqueue(async () => {
      const { api } = this.owner;
      const [inventory, existing] = await Promise.all([
        this.owner.inventory(this.tabId, this.groupIds), api.getSessionRules(),
      ]);
      const { templates, initiators } = this.publicSites ? publicSiteRules(this.publicSites) : { templates: [], initiators: [] };
      for (const host of initiators) this.hosts.add(dnrHost(host));
      for (const rule of templates) rule.condition = { ...rule.condition, ...this.publicMethods };
      const domains = Map.groupBy(this.domains, ([, methods]) => JSON.stringify(methods));
      for (const group of domains.values()) {
        const rule = domainAllow(group.map(([domain]) => domain));
        templates.push({ ...rule, condition: { ...rule.condition, ...group[0][1] } });
      }
      this.allowsAndExceptions = [...templates, ...this.origins.map(([origin, methods]) => ({
        priority: EXACT_GRANT_PRIORITY, action: { type: "allow" },
        condition: { urlFilter: `|${origin}/`, isUrlFilterCaseSensitive: true, ...methods },
      }))];
      const count = this.allowsAndExceptions.length + 1;
      const limit = api.MAX_NUMBER_OF_SESSION_RULES;
      if (!Number.isSafeInteger(limit) || existing.length + count > limit) throw unavailable();
      const filters = [...new Set(templates.map(rule => rule.condition.regexFilter).filter(Boolean))];
      if (filters.length) {
        const regexCount = [...existing, ...templates].filter(rule => rule.condition.regexFilter).length;
        const regexLimit = api.MAX_NUMBER_OF_REGEX_RULES;
        if (!Number.isSafeInteger(regexLimit) || regexCount > regexLimit) throw unavailable();
        const support = await Promise.all(filters.map(regex => api.isRegexSupported({ regex, isCaseSensitive: true })));
        if (support.some(result => result.isSupported !== true)) throw unavailable();
      }
      const used = new Set(existing.map(rule => rule.id));
      for (let id = 1; this.ids.length < count; id++) if (!used.has(id)) this.ids.push(id);
      await this.installInventory(inventory);
    });
  }

  async groupIsCurrent() {
    for (;;) {
      if (this.closed || this.failed) throw unavailable();
      if (this.writing) { await this.writing; continue; }
      const groupIds = this.groupIds();
      if (!groupIds.length && !this.groupMembers?.size) return true;
      const installed = this.groupMembers;
      let members;
      try { members = (await Promise.all(groupIds.map(groupId => this.owner.chrome.tabs.query({ groupId })))).flat(); }
      catch { throw unavailable(); }
      this.owner.observeMembers?.(members);
      if (this.closed || this.failed) throw unavailable();
      if (this.writing || installed !== this.groupMembers) continue;
      // Both a join and a departure can invalidate the installed exemptions.
      return members.length === installed.size && members.every(tab => installed.has(tab.id));
    }
  }

  rearm() {
    // Replace the rules atomically, so earlier input retains its popup guard
    // while Chrome resamples membership for the next command.
    return this.enqueue(async () => {
      if (this.failed) throw unavailable();
      await this.installInventory(await this.owner.inventory(this.tabId, this.groupIds));
    });
  }

  coverWholeTree() {
    // Cleanup must not reuse this scope or trust its inventory. Reapply the
    // known policy without tab exemptions even if a previous update failed.
    this.failed = true;
    this.pending = this.pending.catch(() => {});
    return this.enqueue(async () => {
      await this.update([]);
      this.excludedTabIds = [];
      this.wholeTreeCovered = true;
    });
  }

  include(host) {
    return this.enqueue(async () => {
      const key = dnrHost(host);
      if (this.hosts.has(key)) return;
      this.hosts.add(key);
      await this.update();
    });
  }

  async update(excludedTabIds = this.excludedTabIds) {
    if (this.closed || !this.hosts.size) return;
    const condition = {
      initiatorDomains: [...this.hosts].sort(), resourceTypes: ["main_frame", "sub_frame"],
      ...(excludedTabIds.length ? { excludedTabIds } : {}),
    };
    const addRules = [{ id: this.ids[0], priority: 1, action: { type: "block" }, condition: dnrCondition({ ...condition }) },
      ...this.allowsAndExceptions.map((rule, i) => ({ ...rule, id: this.ids[i + 1],
        condition: dnrCondition({ ...condition, ...rule.condition }) }))];
    await this.owner.api.updateSessionRules({ removeRuleIds: this.ids, addRules });
  }

  noteInput() { this.until = performance.now() + this.owner.activationMs; }

  release() {
    this.leased = false;
    const remaining = this.until - performance.now();
    const change = this.changed;
    this.changed = Promise.withResolvers();
    change.resolve();
    if (remaining <= 0) return this.close();
    this.expiry = setTimeout(() => { void this.close(); }, Math.ceil(remaining));
  }

  close() {
    if (this.closing) return this.closing;
    this.closed = true;
    clearTimeout(this.expiry);
    // A Chrome update may finish after cancellation. Order removal after the
    // last write and hold the reservation until Chrome confirms removal.
    this.closing = this.pending.catch(() => {}).then(() => this.remove());
    return this.closing;
  }

  async remove() {
    try {
      if (this.ids.length) await this.owner.api.updateSessionRules({ removeRuleIds: this.ids });
    } catch {
      // Don't let a later plan inherit or replace rules Chrome hasn't removed.
      setTimeout(() => { void this.remove(); }, RULE_REMOVAL_RETRY_MS);
      return;
    }
    this.owner.active = null;
    this.changed.resolve();
  }
}
