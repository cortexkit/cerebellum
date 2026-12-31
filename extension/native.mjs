import { bounded, DEADLINES, DETACH_MS, Refusal, releaseUnconfirmed } from "./errors.mjs";
import { debuggerError } from "./command-errors.mjs";
import { NavigationBlock } from "./navigation-guard.mjs";
import { ServiceContract } from "./contract.mjs";

export const NATIVE_HOST = "com.cortexkit.cerebellum";
export const MAX_MESSAGE_BYTES = 1024 * 1024;
export const MAX_RESULT_BYTES = 16 * 1024 * 1024;
export const CHUNK_BYTES = 128 * 1024;
const encoder = new TextEncoder();
export const byteLength = value => encoder.encode(typeof value === "string" ? value : JSON.stringify(value)).length;
const nextTurn = () => new Promise(resolve => setTimeout(resolve, 0));

// Cut at Unicode scalar boundaries so UTF-8 byte counts survive native JSON
// serialization; surrogate halves must never be split between ReplyChunks.
export function* chunks(text) {
  let start = 0, bytes = 0;
  for (let i = 0; i < text.length;) {
    const code = text.codePointAt(i);
    const width = code > 0xffff ? 2 : 1;
    const count = code <= 0x7f ? 1 : code <= 0x7ff ? 2 : code <= 0xffff ? 3 : 4;
    if (bytes + count > CHUNK_BYTES) { yield text.slice(start, i); start = i; bytes = 0; }
    bytes += count;
    i += width;
  }
  if (start < text.length) yield text.slice(start);
}

export class NativeBridge {
  constructor(chrome, agent, { beforeConnect, ownsOfflineAgent } = {}) {
    this.chrome = chrome;
    this.agent = agent;
    this.port = null;
    this.epoch = null;
    this.contract = null;
    this.entries = new Map();
    this.highestId = 0;
    this.beforeConnect = beforeConnect;
    this.ownsOfflineAgent = ownsOfflineAgent;
  }

  connect() {
    if (this.port) return;
    if (this.disconnecting) {
      void this.disconnecting.then(() => this.connect());
      return;
    }
    const port = this.chrome.runtime.connectNative(NATIVE_HOST);
    this.port = port;
    let checked;
    this.checking = new Promise(resolve => { checked = resolve; });
    const helloTimer = setTimeout(() => { if (this.port === port && this.epoch === null) this.drop(port); }, DEADLINES.hello);
    this.finishCheck = () => { clearTimeout(helloTimer); checked(); };
    port.onMessage.addListener(frame => {
      if (this.port !== port) return;
      try {
        if (byteLength(frame) > MAX_MESSAGE_BYTES) throw new Refusal("message_too_large");
        if (frame.type === "host_accepted") {
          if (this.epoch !== null || frame.protocol !== 1 || !Number.isSafeInteger(frame.epoch) || frame.epoch <= 0) throw new Refusal("invalid_handshake");
          this.finishCheck();
          this.epoch = frame.epoch;
          this.highestId = 0;
          this.contract = new ServiceContract();
          const release = this.beforeConnect?.();
          if (release) {
            // Demo custody must be returned before even an Attach can run.
            const ready = release.then(() => {
              if (this.port === port) this.agent.connect(frame.epoch, this.contract);
            });
            this.connecting = ready;
            void ready.catch(() => this.drop(port)).finally(() => {
              if (this.connecting === ready) this.connecting = null;
            });
          } else this.agent.connect(frame.epoch, this.contract);
        } else if (frame.type === "host_refused") {
          this.drop(port);
        } else if (frame.type === "relay" && this.epoch !== null) {
          this.receive(frame.message);
        } else throw new Refusal("invalid_frame");
      } catch { this.drop(port); }
    });
    port.onDisconnect.addListener(() => {
      // Chrome reports an unchecked error unless lastError is read in this callback.
      void this.chrome.runtime.lastError;
      this.drop(port, false);
    });
  }

  drop(port = this.port, disconnect = true) {
    if (this.port !== port) return;
    this.finishCheck?.();
    this.port = null;
    this.epoch = null;
    this.contract = null;
    for (const entry of this.entries.values()) {
      entry.cancelled = true;
      if (entry.state) entry.state.cancelled = true;
      clearTimeout(entry.timer);
    }
    this.entries.clear();
    // A failed native connection attempt does not own the offline demo's Agent.
    if (!this.ownsOfflineAgent?.()) {
      this.disconnecting = this.agent.disconnect().catch(() => {}).finally(() => { this.disconnecting = null; });
    }
    if (disconnect) port?.disconnect();
    // Alarms survive worker suspension; reconnecting creates a new server epoch,
    // never a retry of any old invocation or transfer.
    void this.chrome.alarms.create("agent-reconnect", { delayInMinutes: 0.5 });
  }

  post(entry, body) {
    if (!this.port || this.epoch !== entry.epoch || entry.ended) return false;
    const frame = { type: "relay", message: { id: entry.id, epoch: entry.epoch, body } };
    if (byteLength(frame) > MAX_MESSAGE_BYTES) throw new Refusal("message_too_large");
    this.port.postMessage(frame);
    return true;
  }

  receive(message) {
    if (!message || message.epoch !== this.epoch || !Number.isSafeInteger(message.id) || message.id < 0 || Object.keys(message).some(key => !["id", "epoch", "body"].includes(key))) return;
    const body = message.body;
    if (!body || typeof body !== "object") throw new Refusal("invalid_message");
    if (body.type === "goodbye") {
      for (const entry of this.entries.values()) {
        if (entry.route.channel === body.route?.channel && entry.route.epoch === body.route?.epoch) void this.cancel(entry);
      }
      const goodbye = () => this.epoch === message.epoch && this.agent.goodbye(body.route);
      void (this.connecting ? this.connecting.then(goodbye) : this.agent.goodbye(body.route)).catch(() => this.drop());
      return;
    }
    if (message.id === 0) {
      // A later service may send further kinds of messages or members here.
      // Ignore those, so that it can still work with this extension.
      if (body.type === "contract") this.contract.named(body.revision);
      return;
    }
    if (body.type === "attach") {
      if (message.id <= this.highestId) return;
      this.highestId = message.id;
      this.contract.fix();
      const entry = { id: message.id, epoch: message.epoch, contract: this.contract, route: body.route, cancelled: false, ended: false, phase: "attaching" };
      this.entries.set(entry.id, entry);
      // The bridge owns queue order. Refuse overlapping actions rather than
      // creating a second extension queue whose deadlines could hide a hang.
      if (this.entries.size !== 1) { void this.refuse(entry, new Refusal("action_busy")); return; }
      if (!body.route || !Number.isInteger(body.route.channel) || body.route.channel < 0 || body.route.channel > 65535 || !Number.isInteger(body.route.epoch) || body.route.epoch < 0 || body.route.epoch > 0xffffffff) { void this.refuse(entry, new Refusal("invalid_route")); return; }
      const prepare = () => this.agent.prepare(body.route, body.command, message.epoch);
      entry.preparing = this.connecting ? this.connecting.then(() => {
        if (entry.cancelled || this.epoch !== entry.epoch) throw new Refusal("cancelled");
        return prepare();
      }) : prepare();
      void entry.preparing.then(async state => {
        entry.state = state;
        if (entry.cancelled || this.epoch !== entry.epoch) { await this.cancel(entry); return; }
        entry.phase = "attached";
        this.post(entry, { type: "attached", extension_revision: entry.contract.answered });
        entry.timer = setTimeout(() => { void this.refuse(entry, new Refusal("dispatch_deadline")); }, DEADLINES.dispatch);
      }).catch(error => { void this.refuse(entry, error); });
      return;
    }
    const entry = this.entries.get(message.id);
    if (!entry || entry.ended) return;
    if (body.type === "cancel") { void this.cancel(entry); return; }
    if (body.type !== "dispatch" || entry.phase !== "attached" || entry.cancelled) return;
    clearTimeout(entry.timer);
    entry.phase = "dispatched";
    this.post(entry, { type: "dispatched", input_dispatched: false });
    void bounded(this.agent.execute(entry.state).then(result => this.complete(entry, result)), "reply").catch(error => this.refuse(entry, error));
  }

  end(entry) {
    entry.ended = true;
    clearTimeout(entry.timer);
    if (this.entries.get(entry.id) === entry) this.entries.delete(entry.id);
  }

  async cleanup(entry) {
    if (entry.state) await this.agent.finish(entry.state);
  }

  // Whether a plan that failed before it ran has left the tab alone.
  async letGo(error) {
    if (error.attaching) error.detached = await bounded(error.attaching, "cancel", DETACH_MS).catch(() => false);
    return error.detached === true;
  }

  async refuse(entry, error) {
    if (entry.ended || entry.cancelled) return;
    entry.cancelled = true;
    if (entry.state) entry.state.cancelled = true;
    if (error.reason === "reply_deadline" && entry.state?.plan.action === "release_tab") error = releaseUnconfirmed();
    try {
      await this.cleanup(entry);
      await this.letGo(error);
      if (error instanceof NavigationBlock) {
        await error.verifyCustody();
        error = error.report();
      }
      let detail = error.detail ?? {};
      // Chrome can say what happened to the tab only after the plan has stopped.
      if (error.reason === "cancelled" && entry.state?.cancelCause) detail = { ...detail, cancel_cause: entry.state.cancelCause };
      if (detail.interaction_cause && !entry.contract.has(43)) {
        const { interaction_cause: _cause, ...rest } = detail;
        detail = rest;
      }
      // An error without a reason comes from Chrome, outside the plan's own steps.
      if (!error.reason && error.commandMethod) detail = { ...detail, command_error: { method: error.commandMethod, ...debuggerError(error) } };
      // Every refusal carries the contract revision, so cerebellum can tell a
      // refusal from an extension it can't work with apart from an ordinary one.
      this.post(entry, { type: "refused", reason: JSON.stringify({ reason: error.reason ?? "extension_error", ...detail, extension_revision: entry.contract.answered }), input_dispatched: entry.state?.input ?? false, detached: error.detached !== false });
      this.end(entry);
      if (error.detached === false && this.epoch === entry.epoch) this.drop();
    } catch { if (this.epoch === entry.epoch) this.drop(); }
  }

  async cancel(entry) {
    if (entry.ended) return;
    if (entry.cancelling) return entry.cancelling;
    entry.cancelled = true;
    clearTimeout(entry.timer);
    entry.cancelling = (async () => {
      try {
        if (!entry.state && entry.preparing) {
          try { entry.state = await bounded(entry.preparing, "cancel", DETACH_MS); }
          catch (error) { if (!await this.letGo(error)) throw error; }
        }
        if (entry.state) await this.agent.cancel(entry.state);
        await this.cleanup(entry);
        this.post(entry, { type: "cancelled", input_dispatched: entry.state?.input ?? false, detached: true });
        this.end(entry);
      } catch { if (this.epoch === entry.epoch) this.drop(); }
    })();
    return entry.cancelling;
  }

  async complete(entry, result) {
    if (entry.cancelled || entry.ended || this.epoch !== entry.epoch) return;
    await this.cleanup(entry);
    // Every completed result carries the contract revision; cerebellum checks
    // it before decoding anything else in the reply.
    const embedded = entry.state?.navigationGuard?.embedded;
    await embedded?.verifyCustody();
    if (entry.cancelled || entry.ended || this.epoch !== entry.epoch) return;
    result = { ...result, ...embedded?.report(), extension_revision: entry.contract.answered };
    const metadata = { input_dispatched: entry.state?.input ?? false, detached: true };
    const body = { type: "completed", result, ...metadata };
    // Check the whole escaped JSON envelope, not just the unescaped payload.
    const frame = { type: "relay", message: { id: entry.id, epoch: entry.epoch, body } };
    if (byteLength(frame) <= MAX_MESSAGE_BYTES) {
      if (entry.state?.plan.action === "release_tab") this.agent.guardReleasedTab(entry.state);
      else if (entry.state?.tabId !== undefined) await this.agent.guard(entry.state);
      // The tab can have been taken back and handed over again meanwhile.
      if (result.embedded_blocked) {
        delete result.embedded_blocked;
        delete result.embedded_blocked_more;
        Object.assign(result, embedded.report());
      }
      this.post(entry, body);
    } else {
      const text = JSON.stringify(result);
      const bytes = byteLength(text);
      if (bytes > MAX_RESULT_BYTES) throw new Refusal("reply_too_large");
      this.post(entry, { type: "reply_start", bytes, input_dispatched: metadata.input_dispatched });
      let sequence = 0;
      for (const data of chunks(text)) {
        await bounded(nextTurn(), "chunk");
        if (entry.cancelled || entry.ended || this.epoch !== entry.epoch) return;
        if (entry.state?.tabId !== undefined) await this.agent.guard(entry.state);
        this.post(entry, { type: "reply_chunk", sequence: sequence++, data });
      }
      if (entry.cancelled || entry.ended || this.epoch !== entry.epoch) return;
      if (entry.state?.tabId !== undefined) await this.agent.guard(entry.state);
      this.post(entry, { type: "reply_end", ...metadata });
    }
    this.end(entry);
  }
}
