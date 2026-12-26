import { commandFailed, commandRefusal } from "./command-errors.mjs";
import { bounded, Refusal } from "./errors.mjs";
import { BLOCKED_BY_CLIENT } from "./error-page.mjs";

const fields = (value, names) => value && typeof value === "object" && !Array.isArray(value)
  && Object.keys(value).every(key => names.includes(key));
const strings = value => Array.isArray(value) && value.every(item => typeof item === "string" && item.length <= 512);
const suffixOf = (host, suffix) => host === suffix || host.endsWith(`.${suffix}`);
export const isNavigationBlock = reason => ["navigation_blocked", "granted_navigation_blocked"].includes(reason);
const GRANTED_BLOCK_REMEDY = "The navigation guard blocked this approved site, because Chrome can't match its approval exactly. Ask the person to open the page in Chrome and hand the tab over, then take a snapshot.";
const PRIVATE_BLOCK_REMEDY = "Chrome stopped a navigation. Take a snapshot to see what the tab shows. Don't repeat an action that was already sent.";

export class NavigationBlock extends Refusal {
  #block;
  #verified = false;

  constructor(block, navigationDispatched) {
    super("navigation_blocked", PRIVATE_BLOCK_REMEDY, { navigation_dispatched: navigationDispatched });
    this.#block = block;
  }

  async verifyCustody() {
    this.#verified = !!this.#block && await this.#block.custody.verify();
  }

  report() {
    // Check the generation again after the live check, without yielding
    // between this decision and sending the reply.
    const block = this.#block;
    if (!this.#verified || !block.custody.current()) {
      const { navigation_dispatched, input_dispatched } = this.detail;
      return new Refusal("navigation_blocked", PRIVATE_BLOCK_REMEDY, { navigation_dispatched, input_dispatched });
    }
    const { remedy: _privateRemedy, ...detail } = this.detail;
    return new Refusal(block.granted ? "granted_navigation_blocked" : "navigation_blocked",
      block.granted ? GRANTED_BLOCK_REMEDY : undefined,
      { ...detail, origin: block.origin, ...(block.granted ? {} : { approval: block.approval }) });
  }
}

const MAX_NAMED_SITES = 8;

// The sites of embedded pages that the guard stopped while the call went on.
// Naming one follows the same rule as NavigationBlock: only while the route
// still holds the tab.
class EmbeddedBlocks {
  // The custody of each tab, taken when its first block was seen, and the
  // sites. A later custody can't be valid if the first one no longer is.
  #tabs = new Map();
  #verified = new Set();

  note(tabId, origin, custody) {
    if (!custody) return;
    if (!this.#tabs.has(tabId)) this.#tabs.set(tabId, { custody, origins: new Set() });
    this.#tabs.get(tabId).origins.add(origin);
  }

  async verifyCustody() {
    for (const [tabId, { custody }] of this.#tabs) if (await custody.verify()) this.#verified.add(tabId);
  }

  // The members of the reply. Call it without yielding before the reply is sent.
  report() {
    const held = [...this.#tabs].filter(([tabId, { custody }]) => this.#verified.has(tabId) && custody.current());
    const origins = [...new Set(held.flatMap(([, { origins }]) => [...origins]))];
    if (!origins.length) return {};
    const more = origins.length - MAX_NAMED_SITES;
    return { embedded_blocked: origins.slice(0, MAX_NAMED_SITES), ...(more > 0 ? { embedded_blocked_more: more } : {}) };
  }
}

// Loading a page with GET or HEAD needs only the approval to open the site.
// Any other method can carry out the action itself at the destination, so it
// needs the action's approval there. A method Chrome did not name might be
// one of those, so it takes the stricter set.
const isPageLoad = method => method === "GET" || method === "HEAD";

const validLevel = (level, pub) => fields(level, ["origins", "domains", "public_sites"])
  && strings(level.origins) && strings(level.domains)
  && (level.public_sites === undefined || level.public_sites === true && pub !== undefined);

// The destinations one level of the policy allows. The public suffix list is
// large, so the plan carries it once and each level only refers to it.
export const policyLevel = ({ public_sites: sites, ...policy }, name) =>
  ({ ...policy[name], public_sites: policy[name].public_sites ? sites : undefined });

export function validateNavigationPolicy(policy) {
  const pub = policy?.public_sites;
  const settle = policy?.settle;
  if (!fields(policy, ["load", "action", "public_sites", "settle", "fail_closed_on_cancel", "guard_popups"])
      || policy.fail_closed_on_cancel !== true || policy.guard_popups !== true
      || !validLevel(policy.load, pub) || !validLevel(policy.action, pub)
      || (pub !== undefined && (!fields(pub, ["rules", "excluded_suffixes"]) || typeof pub.rules !== "string"
        || pub.rules.length > 512 * 1024 || !strings(pub.excluded_suffixes)))
      || !fields(settle, ["ms", "quiet_ms"]) || !Number.isSafeInteger(settle.ms) || settle.ms < 0 || settle.ms > 30000
      || !Number.isSafeInteger(settle.quiet_ms) || settle.quiet_ms < 1 || settle.quiet_ms > 2000) {
    throw new Refusal("invalid_plan");
  }
}

export function webOrigin(url) {
  try {
    const parsed = new URL(url);
    if (parsed.protocol === "http:" || parsed.protocol === "https:") return parsed;
  } catch { /* Chrome did not supply an HTTP(S) URL. */ }
  return null;
}

export function navigationMatcher({ origins, domains, public_sites: sites }) {
  const exact = new Set(origins);
  const rules = sites && new Set(sites.rules.split(/\r?\n/).filter(line => line && !line.startsWith("//")));
  return url => {
    if (!url) return false;
    if (exact.has(url.origin)) return true;
    if (url.port) return false;
    if (url.protocol === "https:" && domains.some(domain => suffixOf(url.hostname, domain))) return true;
    if (!rules) return false;
    const host = url.hostname.replace(/\.$/, "");
    if (sites.excluded_suffixes.some(suffix => suffixOf(host, suffix))) return false;
    const labels = host.split(".");
    // Like the grant store, require a registrable DNS name under an explicit
    // public suffix rule. This excludes every IP literal, single labels and unlisted DNS
    // suffixes without making DNS requests from the extension.
    if (labels.some(label => !/^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(label)) || /^(?:\d+$|0x)/.test(labels.at(-1))) return false;
    let suffixLength = 0;
    for (let i = 0; i < labels.length; i++) {
      const suffix = labels.slice(i).join(".");
      if (rules.has(`!${suffix}`)) return true;
      if (rules.has(suffix)) suffixLength = Math.max(suffixLength, labels.length - i);
      if (i > 0 && rules.has(`*.${suffix}`)) suffixLength = Math.max(suffixLength, labels.length - i + 1);
    }
    return suffixLength > 0 && labels.length > suffixLength;
  };
}

const SUBFRAME_REQUESTS = { urls: ["http://*/*", "https://*/*"], types: ["sub_frame"] };
// Chrome reports a failed request and, some 10 to 80 ms later, the navigation
// that failed with it, whether a session rule or Fetch stopped the request. A
// request reported longer before belongs to another navigation.
const SAME_FAILURE_MS = 1000;
// How long a plan that is done waits for the navigation error of such a request.
const NAVIGATION_ERROR_WAIT_MS = 500;
export const withoutFragment = url => String(url).split("#", 1)[0];
// Chrome 156 names only the origin of an embedded frame's address in the
// navigation error if a redirect led there; Chrome 159 names all of it.
const originOnly = url => `${webOrigin(url)?.origin}/`;

export class NavigationGuard {
  // With `reportsEmbedded`, an embedded page that only loads doesn't end the
  // call when it is stopped: the reply names its site instead. A service whose
  // contract has no such reply gets a refusal for every block.
  // `onEmbeddedStopped` gets the frame and the error page that Chrome shows in it.
  constructor(chrome, tabId, policy, popups, captureCustody, onRequestBlocked = () => {}, reportsEmbedded = false, onEmbeddedStopped = () => {}) {
    this.chrome = chrome;
    this.tabId = tabId;
    const load = policyLevel(policy, "load");
    this.covers = { load: navigationMatcher(load), action: navigationMatcher(policyLevel(policy, "action")) };
    // Chrome's session rules match these exactly, unlike public sites.
    this.namedLoad = navigationMatcher({ ...load, public_sites: undefined });
    this.popups = popups;
    this.sessions = new Map();
    this.pending = new Set();
    this.reportsEmbedded = reportsEmbedded;
    this.embedded = new EmbeddedBlocks();
    // The last failed request of each embedded frame, by tab and frame.
    this.failedRequests = new Map();
    this.listener = (source, method, params) => {
      if (source.tabId !== tabId || method !== "Fetch.requestPaused" || !this.sessions.has(source.sessionId)) return;
      const url = webOrigin(params.request?.url);
      const approval = isPageLoad(params.request?.method) ? "load" : "action";
      const custody = captureCustody(tabId);
      // Fetch sees each redirect hop as a new request with its own method: a
      // 307 or 308 repeats a POST, a 302 or 303 turns it into a GET. As with
      // the first request, a denied hop is never continued, even on a CDP error.
      const task = (async () => {
        const covered = this.covers[approval](url);
        let scopeFailed = false;
        if (covered && !this.cancelled) {
          // A new document can open a popup as soon as it runs. Add its host
          // before continuing the request, not after a commit notification.
          try { await this.popups.include(url.hostname); }
          catch (error) { scopeFailed = true; this.fail(error); }
        }
        const allow = !this.cancelled && covered && !scopeFailed;
        await this.send(source, allow ? "Fetch.continueRequest" : "Fetch.failRequest", {
          requestId: params.requestId, ...(allow ? {} : { errorReason: "BlockedByClient" }),
        });
        if (!allow && !scopeFailed && url && approval === "load" && await this.isEmbedded(source, params.frameId)) {
          this.embedded.note(tabId, url.origin, custody);
        } else if (!allow && !scopeFailed && url) {
          onRequestBlocked(url.origin);
          this.noteBlock(url, custody, { approval });
          // Chrome's navigation error, which has no method, can arrive first.
          if (this.blocked?.origin === url.origin) this.blocked.approval = approval;
        }
        if (!allow && !url) this.failed = true;
      })().catch(error => {
        if (this.sessions.has(source.sessionId) && !this.stopping) this.fail(error);
      }).finally(() => this.pending.delete(task));
      this.pending.add(task);
    };
    const related = id => id === tabId || popups.popupTabs.has(id);
    this.navigationTarget = ({ sourceTabId, tabId: newTabId }) => {
      // The next input may reuse the armed rules and need to attribute a
      // navigation in the same popup, without a new target-created event.
      if (related(sourceTabId)) popups.popupTabs.add(newTabId);
    };
    this.requestError = ({ tabId: failedTabId, frameId, url, method, timeStamp, error }) => {
      if (related(failedTabId) && error === BLOCKED_BY_CLIENT) {
        this.failedRequests.set(`${failedTabId}:${frameId}`, { url: withoutFragment(url), method, timeStamp });
      }
    };
    this.navigationError = ({ tabId: failedTabId, frameId, documentId, url, error, timeStamp }) => {
      if (!related(failedTabId) || error !== BLOCKED_BY_CLIENT) return;
      // Session rules can block a redirect before Fetch sees that hop. Keep
      // the denied origin so an unobservable Chrome error page does not hide
      // the block. Chrome's error does not identify which rule blocked it.
      // It also omits the request method. If the site is approved for loading
      // but not for the action, the load rules would have let a GET through,
      // so the stopped request was one that needs the action's approval.
      const destination = webOrigin(url);
      if (!destination) return;
      if (reportsEmbedded && Number.isSafeInteger(frameId) && frameId > 0) {
        const key = `${failedTabId}:${frameId}`;
        const request = this.failedRequests.get(key);
        this.failedRequests.delete(key);
        const age = timeStamp - request?.timeStamp;
        if (request && [request.url, originOnly(request.url)].includes(withoutFragment(url))
            && age >= 0 && age <= SAME_FAILURE_MS && isPageLoad(request.method)) {
          // An approved site isn't named: another approval wouldn't load it.
          if (!this.covers.load(destination)) this.embedded.note(failedTabId, destination.origin, captureCustody(failedTabId));
          if (failedTabId === tabId) onEmbeddedStopped(frameId, documentId);
          return;
        }
        // The request may have carried the action itself, so it is a refusal.
      }
      const approval = this.namedLoad(destination) ? "action" : "load";
      const granted = this.covers.action(destination) || approval === "load" && this.covers.load(destination);
      this.noteBlock(destination, captureCustody(failedTabId), granted ? { granted } : { approval });
    };
    chrome.debugger.onEvent.addListener(this.listener);
    chrome.webNavigation.onCreatedNavigationTarget.addListener(this.navigationTarget);
    chrome.webNavigation.onErrorOccurred.addListener(this.navigationError);
    if (reportsEmbedded) chrome.webRequest.onErrorOccurred.addListener(this.requestError, SUBFRAME_REQUESTS);
  }

  // Whether a paused document request belongs to an embedded frame for certain.
  // Child sessions are attached for iframes only. In the tab's own session the
  // main frame is asked for now, so an id from an earlier page can't mislead.
  async isEmbedded({ sessionId }, frameId) {
    if (!this.reportsEmbedded) return false;
    if (sessionId) return true;
    if (typeof frameId !== "string") return false;
    try {
      const main = (await this.send({ tabId: this.tabId }, "Page.getFrameTree")).frameTree?.frame?.id;
      return typeof main === "string" && main !== frameId;
    } catch { return false; }
  }

  noteBlock(destination, custody, why) {
    this.stopped = true;
    if (!custody) return;
    const block = { origin: destination.origin, custody, ...why };
    if (why.granted) this.grantedBlocked ??= block;
    else this.blocked ??= block;
  }

  fail(error) {
    this.failed = true;
    this.failure ??= error;
  }

  async send(target, method, params = {}) {
    try { return await bounded(this.chrome.debugger.sendCommand(target, method, params), "cancel"); }
    catch (error) { throw commandFailed(method, error); }
  }

  async arm(target) {
    if (this.stopping) return;
    if (!this.sessions.has(target.sessionId)) {
      this.sessions.set(target.sessionId, this.send(target, "Fetch.enable", {
        patterns: [{ resourceType: "Document", requestStage: "Request" }],
      }));
    }
    try { await this.sessions.get(target.sessionId); }
    catch (error) {
      if (this.sessions.has(target.sessionId)) this.fail(error);
      this.check();
    }
  }

  forget(sessionId) { this.sessions.delete(sessionId); }

  check(navigationDispatched = false) {
    if (this.stopped) throw new NavigationBlock(this.blocked ?? this.grantedBlocked, navigationDispatched);
    if (this.failed) throw commandRefusal(this.failure);
  }

  async drain() {
    await Promise.allSettled([...this.pending]);
  }

  cancel() { this.cancelled = true; }

  // Chrome's navigation error for a request that failed just before the plan
  // ended is still to come. Without it, the block would be neither named nor
  // refused, and the frame's error page would pass for a page nobody observes.
  async awaitNavigationErrors() {
    const end = performance.now() + NAVIGATION_ERROR_WAIT_MS;
    while (this.failedRequests.size && !this.cancelled && performance.now() < end) {
      await new Promise(resolve => setTimeout(resolve, 10));
    }
  }

  async finish() {
    if (this.finishing) return this.finishing;
    this.stopping = true;
    this.finishing = (async () => {
      // Keep answering events until disable completes on each live session.
      // If a disable fails, the caller still detaches the entire tab target.
      await Promise.allSettled([...this.sessions].map(async ([sessionId, enabling]) => {
        await enabling.catch(() => {});
        if (!this.sessions.has(sessionId)) return;
        try { await this.send(sessionId ? { tabId: this.tabId, sessionId } : { tabId: this.tabId }, "Fetch.disable"); }
        catch (error) { if (this.sessions.has(sessionId)) this.fail(error); }
      }));
      await this.drain();
      await this.awaitNavigationErrors();
    })();
    return this.finishing;
  }

  close() {
    if (this.closing) return this.closing;
    this.stopping = true;
    this.chrome.debugger.onEvent.removeListener(this.listener);
    this.chrome.webNavigation.onCreatedNavigationTarget.removeListener(this.navigationTarget);
    this.chrome.webNavigation.onErrorOccurred.removeListener(this.navigationError);
    if (this.reportsEmbedded) this.chrome.webRequest.onErrorOccurred.removeListener(this.requestError);
    return this.closing = Promise.resolve(this.popups.release());
  }
}
