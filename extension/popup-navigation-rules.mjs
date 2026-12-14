import { Refusal } from "./errors.mjs";

const unavailable = () => new Refusal("cdp_error", "reload the CortexKit extension in chrome://extensions and read again");

function webHost(value) {
  try {
    const origin = new URL(value).origin;
    if (/^https?:\/\//.test(origin)) return new URL(origin).hostname;
  } catch { /* A non-web frame has no HTTP(S) host to add. */ }
  return null;
}

function exactOrigins(origins) {
  // URL parsing alone does not reject every Chrome URL-filter operator. An origin
  // containing one cannot be interpolated as an exact match.
  return [...new Set(origins)].filter(origin => !/[|*^]/.test(origin) && webHost(origin) && new URL(origin).origin === origin);
}

export class PopupNavigationRules {
  constructor(chrome) {
    this.chrome = chrome;
    this.api = chrome.declarativeNetRequest;
    // Session rules can outlive a service worker that Chrome stops. Nothing
    // else in this extension uses them; clear them before a guarded plan arms.
    this.ready = Promise.resolve().then(async () => {
      const stale = await this.api.getSessionRules();
      if (stale.length) await this.api.updateSessionRules({ removeRuleIds: stale.map(rule => rule.id) });
    });
    this.ready.catch(() => {});
  }

  reserve(tabId, policy) {
    if (this.active) throw unavailable();
    const scope = new Scope(this, tabId, policy);
    this.active = scope;
    return scope;
  }
}

class Scope {
  constructor(owner, tabId, policy) {
    this.owner = owner;
    this.tabId = tabId;
    this.origins = exactOrigins(policy.origins);
    // A granted popup can immediately initiate a new navigation without a
    // debugger attached to its tab. Guard its host before the opener can run.
    this.hosts = new Set(this.origins.map(webHost));
    this.ids = [];
    this.pending = owner.ready;
  }

  enqueue(work) {
    this.pending = this.pending.then(async () => {
      if (!this.closed) await work();
    }).catch(() => { throw unavailable(); });
    return this.pending;
  }

  arm() {
    return this.enqueue(async () => {
      const { chrome, api } = this.owner;
      const [tabs, frames, existing] = await Promise.all([
        chrome.tabs.query({}), chrome.webNavigation.getAllFrames({ tabId: this.tabId }), api.getSessionRules(),
      ]);
      // Only ids are used from the full tab inventory. Existing tabs other
      // than the handed tab must be excluded even if they are on its host.
      if (!tabs.some(tab => tab.id === this.tabId) || !tabs.every(tab => Number.isSafeInteger(tab.id))
          || !frames?.some(frame => frame.frameId === 0 && typeof frame.url === "string")) throw unavailable();
      this.excludedTabIds = tabs.map(tab => tab.id).filter(id => id !== this.tabId);
      for (const frame of frames) {
        const host = webHost(frame.url);
        if (host) this.hosts.add(host);
      }
      const count = this.origins.length + 1;
      const limit = api.MAX_NUMBER_OF_SESSION_RULES;
      if (!Number.isSafeInteger(limit) || existing.length + count > limit) throw unavailable();
      const used = new Set(existing.map(rule => rule.id));
      for (let id = 1; this.ids.length < count; id++) if (!used.has(id)) this.ids.push(id);
      await this.update();
    });
  }

  include(host) {
    return this.enqueue(async () => {
      if (this.hosts.has(host)) return;
      this.hosts.add(host);
      await this.update();
    });
  }

  async update() {
    if (this.closed || !this.hosts.size) return;
    const condition = {
      initiatorDomains: [...this.hosts].sort(), resourceTypes: ["main_frame", "sub_frame"],
      ...(this.excludedTabIds.length ? { excludedTabIds: this.excludedTabIds } : {}),
    };
    // Allow only explicit HTTP(S) origins. The start anchor plus slash after
    // authority excludes other schemes, subdomains and non-granted ports.
    // Domain and public-suffix grants do not become broader DNR allow rules.
    const addRules = [{ id: this.ids[0], priority: 1, action: { type: "block" }, condition },
      ...this.origins.map((origin, i) => ({ id: this.ids[i + 1], priority: 2, action: { type: "allow" },
        condition: { ...condition, urlFilter: `|${origin}/`, isUrlFilterCaseSensitive: true } }))];
    await this.owner.api.updateSessionRules({ removeRuleIds: this.ids, addRules });
  }

  close() {
    if (this.closing) return this.closing;
    this.closed = true;
    // A Chrome update may finish after cancellation. Order removal after the
    // last write and hold the reservation until Chrome confirms removal.
    this.closing = this.pending.catch(() => {}).then(async () => {
      if (this.ids.length) {
        const remove = () => this.owner.api.updateSessionRules({ removeRuleIds: this.ids });
        await remove().catch(remove);
      }
      this.owner.active = null;
    }).catch(() => { throw unavailable(); });
    return this.closing;
  }
}
