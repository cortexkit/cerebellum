const FILTER = { urls: ["http://*/*", "https://*/*"], types: ["main_frame", "sub_frame"] };
const MAX_FRAMES = 256;
const requestUrl = url => url.split("#", 1)[0];

export class DocumentPeers {
  constructor(chrome, tabs) {
    this.chrome = chrome;
    this.tabs = tabs;
    this.records = new Map();
  }

  listen() {
    const { webNavigation: nav, webRequest: req } = this.chrome;
    const listener = (event, update, filter) => {
      const callback = details => this.observe(details, update);
      if (filter) event.addListener(callback, filter);
      else event.addListener(callback);
    };
    listener(nav.onBeforeNavigate, this.begin);
    listener(req.onBeforeRequest, this.request, FILTER);
    listener(req.onResponseStarted, this.response, FILTER);
    listener(req.onCompleted, this.response, FILTER);
    listener(req.onErrorOccurred, this.abortRequest, FILTER);
    listener(nav.onErrorOccurred, this.abortNavigation);
    listener(nav.onCommitted, this.commit);
  }

  observe(details, update) {
    const tabId = details.tabId;
    const member = this.tabs.tabs.get(tabId);
    if (!member) return;
    let record = this.records.get(tabId);
    if (record?.member !== member) {
      record = { member, pending: new Map(), committed: new Map(), tail: Promise.resolve() };
      this.records.set(tabId, record);
    }
    // Keep Chrome's callback order even when membership checks finish in a
    // different order. Do not retain response facts until the group is checked.
    record.tail = record.tail.then(async () => {
      if (this.records.get(tabId) !== record || this.tabs.tabs.get(tabId) !== member) return;
      await this.tabs.eligible(tabId);
      if (this.records.get(tabId) === record && this.tabs.tabs.get(tabId) === member) update.call(this, record, details);
    }).catch(() => this.records.get(tabId) === record && this.withdraw(tabId));
  }

  withdraw(tabId) { this.records.delete(tabId); }

  begin(record, details) {
    const { frameId, url, timeStamp, parentDocumentId } = details;
    const pending = record.pending;
    const ambiguous = pending.has(frameId);
    if (pending.size >= MAX_FRAMES) pending.clear();
    pending.set(frameId, { url: requestUrl(url), timeStamp, parentDocumentId, ambiguous });
  }

  request(record, details) {
    const pending = record.pending.get(details.frameId);
    if (!pending) return;
    if (details.timeStamp <= pending.timeStamp || details.parentDocumentId !== pending.parentDocumentId
      || (pending.id ? pending.id !== details.requestId : pending.url !== requestUrl(details.url))
      || pending.peer) pending.ambiguous = true;
    pending.id = details.requestId;
    pending.url = requestUrl(details.url);
    pending.requested = details.timeStamp;
  }

  response(record, details) {
    const pending = record.pending.get(details.frameId);
    if (!pending || pending.id !== details.requestId) return;
    if (details.fromCache || typeof details.ip !== "string" || !details.ip || details.ip.length > 64
      || details.timeStamp <= pending.requested || requestUrl(details.url) !== pending.url
      || details.parentDocumentId !== pending.parentDocumentId || (pending.peer && pending.peer !== details.ip)) {
      pending.ambiguous = true;
    } else {
      pending.peer = details.ip;
      pending.responded = details.timeStamp;
    }
  }

  abortRequest(record, details) {
    const pending = record.pending.get(details.frameId);
    if (pending?.id === details.requestId) pending.ambiguous = true;
  }

  abortNavigation(record, { frameId }) { record.pending.delete(frameId); }

  commit(record, details) {
    const { frameId, documentId, parentDocumentId, timeStamp } = details;
    const pending = record.pending.get(frameId);
    record.pending.delete(frameId);
    record.committed.delete(frameId);
    // Chrome omits documentId on navigation requests. Bind the address only
    // after a single request has been observed between navigation and commit.
    if (!documentId || !pending?.peer || pending.ambiguous || pending.responded >= timeStamp
      || pending.parentDocumentId !== parentDocumentId || pending.url !== requestUrl(details.url)) return;
    if (record.committed.size >= MAX_FRAMES) record.committed.clear();
    record.committed.set(frameId, { documentId, peer: pending.peer });
  }

  address(tabId, frameId, documentId) {
    const record = this.records.get(tabId);
    if (!record || record.member !== this.tabs.tabs.get(tabId)) return;
    const entry = record.committed.get(frameId);
    if (entry && entry.documentId === documentId) return entry.peer;
  }
}
