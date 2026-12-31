import { bounded, Refusal } from "./errors.mjs";
import { isErrorDocument } from "./error-page.mjs";
import { diagnosticErrorMessage, diagnosticReason, probeDiagnosticsEnabled, probeReadDiagnostic } from "./read-diagnostics.mjs";

// cerebellum words each problem (user_browser/observer.rs).
export const observerUnavailable = (problem = "baseline_changed") => new Refusal("observer_unavailable", undefined, { observer_problem: problem });
const markUnavailable = (record, problem = "sample_failed") => {
  if (!record.coverageLost) record.continuity += 1;
  record.coverageLost = true;
  record.available = false;
  record.observerProblem = problem;
};

const problemForMessage = reason => ({
  no_receiver: "no_receiver", port_closed: "port_closed", frame_removed: "document_changed",
  host_permission_missing: "host_access_unavailable", access_denied: "host_access_unavailable",
  dispatch_deadline: "sample_timeout",
})[reason] ?? "sample_failed";

// How long the observer may take to acknowledge the mark of the next input.
export const MARK_ACK_MS = 1000;

const DEFAULT_STAMP_WINDOW_MS = 2;
const WINDOWS_STAMP_WINDOW_MS = 32;
const MIN_STAMP_BACKDATE_MS = 1000;
const MAX_STAMP_BACKDATE_MS = 30_000;
const CLEANUP_STAMP_BACKDATE_MS = 60_000;
const stampSpacing = windowMs => 2 * windowMs + 1;

// The trusted event types sentinel.js counts. Keep this list identical to its
// `types` (a test compares them): a cause code names only one of these.
export const OBSERVED_INPUT_EVENTS = ["pointerdown", "pointerup", "mousedown", "mouseup", "click", "dblclick", "keydown", "keypress", "keyup", "beforeinput", "input", "wheel", "touchstart", "touchend"];

// How long a page may have been on screen without an observer and still count
// as untouched by the person. It covers a page that redirects as soon as it
// loads, before the observer could be installed.
const UNWATCHED_LIMIT_MS = 500;
const fromBrowserControls = ({ transitionQualifiers = [] }) =>
  transitionQualifiers.some(qualifier => ["from_address_bar", "forward_back"].includes(qualifier));
const startedByPerson = info => fromBrowserControls(info)
  || info.transitionType !== undefined && !["link", "form_submit"].includes(info.transitionType);

const frameKind = frameId => frameId === 0 ? "main" : "subframe";
// Why the interaction epoch last moved, as a short closed code returned with
// the document state: `input.<event>.<main|subframe>` or `navigation.main`.
// It names an event type and a frame kind, never page text or a URL.
const inputCause = (kind, frameId) => OBSERVED_INPUT_EVENTS.includes(kind) ? `input.${kind}.${frameKind(frameId)}` : undefined;

// Only group members are instrumented. The observer has no debugger dependency,
// so human input while the per-action debugger is detached still invalidates refs.
export class InteractionEpochs {
  constructor(chrome, tabs, onPerson = () => {}) {
    this.chrome = chrome;
    this.tabs = tabs;
    this.onPerson = onPerson;
    this.records = new Map();
    this.installing = new WeakMap();
    this.recentInputStamps = new Map();
    this.nextMark = 0;
    this.markPrefix = crypto.randomUUID();
    this.inputStampWindow = bounded(Promise.resolve().then(() => chrome.runtime.getPlatformInfo()), "dispatch", MARK_ACK_MS)
      .then(info => info?.os === "win" ? WINDOWS_STAMP_WINDOW_MS : DEFAULT_STAMP_WINDOW_MS, () => DEFAULT_STAMP_WINDOW_MS);
  }

  record(tabId) {
    if (!this.records.has(tabId)) this.records.set(tabId, { epoch: 0, continuity: 0, documents: new Map(), lastInputStamps: new Map(), available: false, coverageLost: false, installAttempts: new Map(), navigationGeneration: 0, confirmedDocuments: new Map(), errorDocuments: new Map(), starting: undefined, shown: undefined, loadBlocked: false, requestBlockedAt: undefined, cause: undefined });
    return this.records.get(tabId);
  }

  // A navigation the agent did not start. Only the main frame counts: a
  // person starts a main-frame navigation from the browser itself (address
  // bar, back, reload) with no page input to observe. A child frame navigates
  // by page script, by input inside a frame, or by the back button walking a
  // frame's history. Input inside any live frame is already counted there,
  // since every live frame runs the observer (a sample needs every frame to
  // answer), and the child's new document changes continuity when it
  // commits, which refuses saved input as observer_unavailable.
  bump(tabId, frameId = 0) {
    if (!this.tabs.tabs.has(tabId) || frameId !== 0) return false;
    const record = this.record(tabId);
    // markUnavailable changes continuity, which input compares with its saved
    // read. Without coverage, the page itself may be navigating after the
    // agent's click, and Chrome only says so when it commits: see
    // navigationCommitted.
    if (record.coverageLost) return false;
    this.countNavigation(record);
    return true;
  }

  countNavigation(record) {
    record.epoch += 1;
    record.cause = "navigation.main";
  }

  // Remember who started the main frame's next document. `source` is "agent"
  // for Page.navigate, "click" for the first navigation after the agent's
  // click, "counted" if bump already counted it, or undefined if unknown.
  navigationStarted({ tabId, frameId, timeStamp }, source) {
    if (frameId === 0) this.record(tabId).starting = { source, at: timeStamp ?? Date.now() };
  }

  // Count a person's main-frame navigation that bump could not count, because
  // it was taken for the click's own or observation was already lost. Without
  // this, a read after a click could show a page the person opened as the
  // click's result. Must run before `committed` replaces the install attempt.
  navigationCommitted(info) {
    if (info.frameId !== 0) return;
    const record = this.record(info.tabId);
    const { starting, shown } = record;
    record.starting = undefined;
    record.shown = { documentId: info.documentId, at: info.timeStamp ?? Date.now() };
    // There is nothing to read on a blank page, and a new tab commits one.
    if (info.url === "about:blank" || ["agent", "counted"].includes(starting?.source)) return;
    if (!startedByPerson(info)) {
      if (!starting || starting.source === "click") return;
      // Chrome gives a script's own redirect and a script run by the person's
      // click the same qualifier. The page left behind must have been watched:
      // observe counts input there.
      const attempt = record.installAttempts.get(0);
      const watchedAt = attempt?.documentId === shown?.documentId && attempt?.installedAt || Infinity;
      const unwatchedMs = Math.min(watchedAt, starting.at) - shown?.at;
      if (info.transitionQualifiers?.includes("client_redirect") && unwatchedMs <= UNWATCHED_LIMIT_MS) return;
    }
    this.countNavigation(record);
  }

  // The refusal for a tab whose counter moved, with the code of what moved it.
  moved(tabId) {
    const { cause } = this.record(tabId);
    return new Refusal("interaction_epoch_changed", undefined, cause ? { interaction_cause: cause } : {});
  }

  // The address changed without a new document, so neither bump nor
  // navigationCommitted sees it. A site that swaps views this way does so for
  // the Back button and the address bar too, and those give the page no input
  // to observe. Only Chrome's qualifier tells them from the page's own
  // pushState or link, which must not count.
  addressChangedInPage(info) {
    if (info.frameId === 0 && fromBrowserControls(info)) this.countNavigation(this.record(info.tabId));
  }

  forget(tabId) {
    this.records.delete(tabId);
  }

  // Chrome replaced the tab's page together with its id. The new page is
  // observed from scratch, but its counters go on from the old ones: input
  // saved with a read of the old page must never match the new one.
  replace(addedId, removedId) {
    const previous = this.records.get(removedId);
    this.records.delete(removedId);
    this.records.delete(addedId);
    if (!previous) return;
    const record = this.record(addedId);
    record.epoch = previous.epoch;
    record.continuity = previous.continuity + 1;
    this.countNavigation(record);
  }

  // The navigation guard stopped a page load in an embedded frame, and Chrome
  // shows its error page there. That page never has an observer, but it replaced
  // the one the person could use, whose observer reported their input as it
  // happened. So samples can skip it, and what was read of the rest of the tab
  // stays valid. A new page in the frame has another document and needs an
  // observer again. If Chrome didn't name a new document, nothing was replaced.
  embeddedLoadStopped(tabId, frameId, documentId) {
    const record = this.records.get(tabId);
    if (!record || frameId === 0 || !documentId || record.confirmedDocuments.get(frameId) === documentId) return;
    record.errorDocuments.set(frameId, documentId);
  }

  // Whether the frame's page didn't answer because a stopped load replaced it
  // after the frames were listed. Then `frame` gets the error page's document.
  // The old page can stop answering a few milliseconds before Chrome's
  // navigation error arrives, which embeddedLoadStopped needs.
  async stoppedMeanwhile(tabId, frame, record) {
    for (const end = performance.now() + 250; performance.now() < end; await new Promise(resolve => setTimeout(resolve, 10))) {
      const frames = await bounded(this.chrome.webNavigation.getAllFrames({ tabId }), "dispatch").catch(() => null);
      const current = frames?.find(({ frameId }) => frameId === frame.frameId);
      if (!current?.documentId || current.documentId !== frame.documentId && !current.errorOccurred) return false;
      if (record.errorDocuments.get(frame.frameId) === current.documentId) {
        frame.documentId = current.documentId;
        return true;
      }
    }
    return false;
  }

  beginAction(tabId) {
    const record = this.record(tabId);
    const action = { record, marks: new Map() };
    record.action = action;
    return action;
  }

  endAction(action) {
    if (action && action.record.action === action) delete action.record.action;
    action?.marks.clear();
  }

  async inputStamp(tabId, frameId) {
    const windowMs = await this.inputStampWindow;
    const spacing = stampSpacing(windowMs);
    // At the one-second floor, leave room for the Windows renderer's wall
    // clock to lag the worker's. The renderer still checks its own floor.
    const minBackdate = MIN_STAMP_BACKDATE_MS + (windowMs === WINDOWS_STAMP_WINDOW_MS ? windowMs : 0);
    const record = this.records.get(tabId);
    const age = record?.documents.get(frameId)?.age;
    const sentAt = Date.now();
    const last = record?.lastInputStamps.get(frameId) ?? -Infinity;
    // Sampled age cannot grow ahead of the renderer's actual age. Leave both
    // match windows and a gap between the last stamp and the next one.
    const earliest = Math.max(last + spacing, Math.ceil(sentAt - Math.min(MAX_STAMP_BACKDATE_MS, age - 200)));
    const stamp = this.separateInputStamp(earliest, spacing, 1);
    return { stamp, age, sentAt, windowMs, minBackdate, delay: Math.max(0, stamp + minBackdate - sentAt) };
  }

  separateInputStamp(stamp, spacing, direction) {
    // A command can land in a different frame. Keep the same gap from
    // recently issued stamps, even if two documents loaded at the same time.
    const now = performance.now();
    for (const [value, issued] of this.recentInputStamps) {
      if (now - issued < MAX_STAMP_BACKDATE_MS + MIN_STAMP_BACKDATE_MS) break;
      this.recentInputStamps.delete(value);
    }
    for (const value of [...this.recentInputStamps.keys()].sort((a, b) => direction * (a - b))) {
      if (Math.abs(stamp - value) < spacing) stamp = value + direction * spacing;
    }
    return stamp;
  }

  async cleanupTimestamp(tabId, frameId) {
    const spacing = stampSpacing(await this.inputStampWindow);
    const last = this.records.get(tabId)?.lastInputStamps.get(frameId) ?? Infinity;
    // An unmarked release must not accidentally spend the latest mark if
    // the renderer has not yet handled close.
    const stamp = this.separateInputStamp(Math.min(Date.now() - CLEANUP_STAMP_BACKDATE_MS, last - spacing), spacing, -1);
    this.recentInputStamps.set(stamp, performance.now());
    return stamp / 1000;
  }

  // With `mayRetry`, a mark whose stamp the sentinel could not place on its
  // clock resolves to undefined and leaves the saved read valid: the page
  // answered, no input was sent, and only this clock measurement failed. The
  // caller must repeat its final checks before it asks for another mark.
  async markInput(tabId, action, frameId, declaration, stamped = false, deadline = Infinity, mayRetry = false) {
    const record = this.records.get(tabId);
    const previous = record?.documents.get(frameId);
    const continuity = record?.continuity;
    const current = () => record && this.records.get(tabId) === record && record.action === action
      && record.available && !record.coverageLost && record.continuity === continuity
      && record.documents.get(frameId)?.documentId === previous?.documentId;
    const unavailable = problem => {
      const error = observerUnavailable(problem);
      error.detail.input_dispatched = false;
      return error;
    };
    if (!action || !previous || !current()) {
      probeReadDiagnostic("input_mark_ack", { elapsedMicros: 0, acknowledged: false });
      throw unavailable(record?.observerProblem);
    }
    const sample = stamped ? await this.inputStamp(tabId, frameId) : undefined;
    if (!current()) throw unavailable(record?.observerProblem);
    if (sample && sample.delay !== 0) throw unavailable();
    const timestamp = sample ? sample.stamp / 1000 : undefined;
    if (sample) {
      this.recentInputStamps.set(sample.stamp, performance.now());
      record.lastInputStamps.set(frameId, sample.stamp);
    }
    const mark = `${this.markPrefix}:${++this.nextMark}`;
    const chromeDocument = record.confirmedDocuments.get(frameId);
    const target = chromeDocument ? { documentId: chromeDocument } : { frameId };
    const send = (operation, fields = {}) => this.chrome.tabs.sendMessage(tabId, {
      kind: "agent-sentinel", operation, mark, documentId: previous.documentId, ...fields,
    }, target);
    const close = () => {
      // A late or lost close cannot authorize anything beyond the sentinel's
      // expiry. Attempt it even if the mark's reply was lost.
      try { send("close").catch(() => {}); } catch {}
    };
    const start = performance.now();
    let elapsed;
    let acknowledged = false;
    let problem;
    try {
      const limit = Math.min(MARK_ACK_MS, Math.floor(deadline - start));
      if (limit <= 0) {
        problem = "sample_timeout";
        throw unavailable(problem);
      }
      // Only the probe asks the sentinel to keep why each unattributed event
      // missed; otherwise history holds no per-event timing of the person's input.
      const reply = await bounded(send("mark", { ...declaration, ...(sample && { timestamp, stampWindowMs: sample.windowMs }),
        ...(probeDiagnosticsEnabled() && { diagnostics: true }) }), "dispatch", limit);
      elapsed = performance.now() - start;
      if (elapsed > limit) {
        problem = "sample_timeout";
        throw unavailable(problem);
      }
      if (!current()) throw unavailable();
      if (reply?.documentId !== previous.documentId) problem = "observer_replaced";
      else if (reply.mark !== mark) problem = "sample_failed";
      else if (reply.sequence < previous.sequence || reply.observedAt < previous.observedAt) problem = "history_gap";
      else if (sample && (!Number.isFinite(reply.age) || reply.age < sample.age)) problem = "sample_failed";
      else if (sample && reply.stampAccepted !== true && !mayRetry) problem = "sample_failed";
      if (problem) throw unavailable(problem);
      try { this.accept(tabId, frameId, reply); }
      catch { problem = "history_gap"; throw unavailable(problem); }
      if (sample && reply.stampAccepted !== true) {
        close();
        return undefined;
      }
      acknowledged = true;
      return {
        close,
        timestamp,
        // What a checked edit must present to the sentinel (see edit-text.mjs).
        request: { mark, documentId: previous.documentId, sequence: reply.sequence },
        dispatched: () => {
          if (!current()) throw unavailable(record.observerProblem);
          if (performance.now() >= deadline) throw unavailable("sample_timeout");
          if (sample && Date.now() - sample.stamp < sample.minBackdate) throw unavailable();
          // Samples can recover delayed notifications after close. Retain the
          // mark identity, not its expectations, until this action is done.
          action.marks.set(mark, { frameId, documentId: previous.documentId, continuity, sequence: reply.sequence });
        },
      };
    } catch (error) {
      close();
      if (current()) markUnavailable(record, problem ?? problemForMessage(diagnosticReason(error)));
      throw unavailable(record.observerProblem);
    } finally {
      probeReadDiagnostic("input_mark_ack", { elapsedMicros: Math.round((elapsed ?? performance.now() - start) * 1000), acknowledged,
        ...(sample && { frameAgeMs: Math.round(sample.age), backdateMs: sample.sentAt - sample.stamp }) });
    }
  }

  async observe(message, sender) {
    if (!sender.tab || sender.id !== this.chrome.runtime.id) return;
    const member = this.tabs.tabs.get(sender.tab.id);
    try { await this.tabs.eligible(sender.tab.id, member); } catch { return; }
    if (this.tabs.tabs.get(sender.tab.id) !== member) return;
    const record = this.record(sender.tab.id);
    const confirmed = record.confirmedDocuments.get(sender.frameId);
    // Chrome can deliver a message from the previous document after the new
    // document answered a read. Only a direct sample can confirm a new document.
    if (confirmed && sender.documentId && sender.documentId !== confirmed) {
      // Before that sample, it can also come from the new document. Input
      // there is not the agent's, and that document can be gone, taking its
      // history with it, before a sample reads it. Count it now.
      if (record.coverageLost && message.sequence > 0) {
        record.epoch += 1;
        record.cause = inputCause(message.interactions?.at(-1)?.kind, sender.frameId);
        this.onPerson(sender.tab.id);
      }
      return;
    }
    try { this.accept(sender.tab.id, sender.frameId, message); }
    catch (error) { markUnavailable(record, "history_gap"); throw error; }
  }

  accept(tabId, frameId, observation) {
    if (!observation || ("enabled" in observation && !observation.enabled) || typeof observation.documentId !== "string" || !Number.isSafeInteger(observation.sequence) || observation.sequence < 0 || !Number.isFinite(observation.observedAt) || !Array.isArray(observation.interactions)) {
      throw new Refusal("interaction_continuity_lost");
    }
    const record = this.record(tabId);
    const previous = record.documents.get(frameId);
    const sameDocument = previous?.documentId === observation.documentId;
    if (sameDocument && observation.sequence < previous.sequence) {
      return; // An older asynchronous notification cannot roll the counter back.
    }
    let sequence = sameDocument ? previous.sequence : 0;
    let increments = 0;
    let cause;
    for (const event of observation.interactions) {
      if (!Number.isSafeInteger(event.sequence) || !Number.isFinite(event.at) || event.at > observation.observedAt) throw new Refusal("interaction_continuity_lost");
      if (event.sequence <= sequence) continue;
      if (event.sequence !== sequence + 1) throw new Refusal("interaction_continuity_lost");
      sequence = event.sequence;
      const mark = record.action?.marks.get(event.agent);
      if (!(mark && sameDocument && !record.coverageLost && mark.frameId === frameId
          && mark.documentId === observation.documentId && mark.continuity === record.continuity && event.sequence > mark.sequence)) {
        increments += 1;
        cause = inputCause(event.kind, frameId);
        // Only the probe build logs this: name an event counted as the
        // person's during a plan, and why the sentinel did not match it.
        if (record.action) {
          probeReadDiagnostic("input_unattributed", { tabId, frameId, sequence: event.sequence, kind: event.kind,
            miss: event.miss, offsetTenthsMs: event.offsetTenthsMs, agentTagged: event.agent !== undefined });
        }
      }
    }
    // Missing events cannot be attributed. Fail closed on truncated history.
    if (sequence !== observation.sequence) throw new Refusal("interaction_continuity_lost");
    if (!sameDocument) record.continuity += 1;
    record.epoch += increments;
    if (increments) record.cause = cause;
    const age = Number.isFinite(observation.age) && observation.age >= 0 ? observation.age : undefined;
    record.documents.set(frameId, { documentId: observation.documentId, sequence,
      age: sameDocument && previous.age !== undefined ? Math.max(previous.age, age ?? 0) : age,
      observedAt: Math.max(sameDocument ? previous.observedAt : 0, observation.observedAt) });
    if (increments) this.onPerson(tabId);
  }

  async sample(tabId, stage = "sample", recover = false) {
    const member = this.tabs.tabs.get(tabId);
    await this.tabs.eligible(tabId, member);
    const requireMember = () => {
      if (this.tabs.tabs.get(tabId) !== member) throw observerUnavailable();
    };
    requireMember();
    const record = this.record(tabId);
    if (!recover && record.coverageLost) throw observerUnavailable(record.observerProblem);
    const generation = record.navigationGeneration;
    let frames;
    try { frames = await bounded(this.chrome.webNavigation.getAllFrames({ tabId }), "dispatch"); }
    catch (error) {
      probeReadDiagnostic("sample_failed", { tabId, stage, step: "frame_list", reason: diagnosticReason(error) });
      markUnavailable(record, "frame_list_unavailable");
      throw observerUnavailable(record.observerProblem);
    }
    requireMember();
    if (!frames?.length || frames.length > 256 || frames.some(frame => !Number.isSafeInteger(frame.frameId) || frame.frameId < 0)) {
      markUnavailable(record, "frame_list_unavailable");
      probeReadDiagnostic("sample_failed", { tabId, stage, step: "frame_list", reason: frames?.length ? "observer_unavailable" : "no_frames", frameCount: frames?.length ?? 0 });
      throw observerUnavailable(record.observerProblem);
    }
    const live = new Set(frames.map(frame => frame.frameId));
    for (const id of record.documents.keys()) {
      if (!live.has(id)) { record.documents.delete(id); record.continuity += 1; }
    }
    for (const frame of frames) {
      await this.tabs.eligible(tabId, member);
      requireMember();
      const request = timeout => bounded(this.chrome.tabs.sendMessage(tabId, { kind: "agent-sentinel", operation: "sample" }, frame.documentId ? { documentId: frame.documentId } : { frameId: frame.frameId }), "dispatch", timeout);
      const errorDocument = () => !!frame.documentId && record.errorDocuments.get(frame.frameId) === frame.documentId;
      if (errorDocument()) { record.documents.delete(frame.frameId); continue; }
      const saved = record.documents.get(frame.frameId);
      let observation;
      try { observation = await request(); }
      catch (error) {
        let reason = diagnosticReason(error);
        probeReadDiagnostic("sample_failed", { tabId, stage, step: "frame_message", frameId: frame.frameId, reason });
        const transient = ["no_receiver", "port_closed"].includes(reason);
        if (transient && frame.documentId && saved && record.confirmedDocuments.get(frame.frameId) === frame.documentId && !record.coverageLost) {
          // A dropped reply is not necessarily lost coverage. Ask the same
          // Chrome document once, without injecting or rebinding its observer.
          await this.tabs.eligible(tabId, member);
          requireMember();
          try { observation = await request(250); }
          catch (retryError) { reason = diagnosticReason(retryError); }
          if (observation && observation.documentId !== saved.documentId) {
            markUnavailable(record, "observer_replaced");
            throw observerUnavailable(record.observerProblem);
          }
          if (observation && (observation.sequence < saved.sequence || observation.observedAt < saved.observedAt)) {
            markUnavailable(record, "history_gap");
            throw observerUnavailable(record.observerProblem);
          }
        }
        if (!observation && transient && !recover && await this.stoppedMeanwhile(tabId, frame, record)) {
          record.documents.delete(frame.frameId);
          continue;
        }
        if (!observation) {
          markUnavailable(record, problemForMessage(reason));
          // Only a new read may repair a missing receiver and establish a new
          // baseline. Input never reinstalls an observer.
          if (!recover || !["no_receiver", "port_closed"].includes(reason)) throw observerUnavailable(record.observerProblem);
          if (!await this.install(tabId, frame.frameId, frame.documentId, true, member)) {
            if (!errorDocument()) throw observerUnavailable(record.observerProblem);
            record.documents.delete(frame.frameId);
            continue;
          }
          await this.tabs.eligible(tabId, member);
          requireMember();
          try { observation = await request(); }
          catch (retryError) {
            probeReadDiagnostic("sample_failed", { tabId, stage, step: "frame_message", frameId: frame.frameId, reason: diagnosticReason(retryError) });
            markUnavailable(record, problemForMessage(diagnosticReason(retryError)));
            throw observerUnavailable(record.observerProblem);
          }
        }
      }
      requireMember();
      const previous = record.documents.get(frame.frameId);
      try { this.accept(tabId, frame.frameId, observation); }
      catch (error) {
        markUnavailable(record, "history_gap");
        probeReadDiagnostic("sample_failed", { tabId, stage, step: "observation", frameId: frame.frameId,
          reason: diagnosticReason(error), enabled: observation?.enabled, sequence: observation?.sequence,
          previousSequence: previous?.sequence, historyLength: Array.isArray(observation?.interactions) ? observation.interactions.length : undefined,
          sameDocument: typeof observation?.documentId === "string" && observation.documentId === previous?.documentId });
        throw observerUnavailable(record.observerProblem);
      }
    }
    await this.tabs.eligible(tabId, member);
    requireMember();
    if (generation !== record.navigationGeneration) {
      markUnavailable(record, "document_changed");
      throw observerUnavailable(record.observerProblem);
    }
    if (!recover && record.coverageLost) throw observerUnavailable(record.observerProblem);
    record.available = true;
    record.confirmedDocuments = new Map(frames.map(frame => [frame.frameId, frame.documentId]));
    if (recover) record.coverageLost = false;
    delete record.observerProblem;
    return record.epoch;
  }

  async install(tabId, frameId, documentId, retry = false, member = this.tabs.tabs.get(tabId)) {
    await this.tabs.eligible(tabId, member);
    if (this.tabs.tabs.get(tabId) !== member) return false;
    const record = this.record(tabId);
    if (frameId === undefined) {
      let frames;
      try { frames = await bounded(this.chrome.webNavigation.getAllFrames({ tabId }), "dispatch"); }
      catch { markUnavailable(record, "frame_list_unavailable"); return false; }
      if (!frames?.length || frames.length > 256 || frames.some(frame => !Number.isSafeInteger(frame.frameId) || frame.frameId < 0)) { markUnavailable(record); return false; }
      const installed = await Promise.all(frames.map(frame => this.install(tabId, frame.frameId, frame.documentId, false, member)));
      return installed.every(Boolean);
    }
    const slot = frameId;
    const key = `${slot}:${documentId ?? ""}`;
    let installing = this.installing.get(record);
    if (!installing) this.installing.set(record, installing = new Map());
    if (installing.has(key)) return installing.get(key);
    let attempts = record.installAttempts.get(slot);
    if (!attempts || attempts.documentId !== documentId) {
      attempts = { documentId, count: 0, installed: false };
      record.installAttempts.set(slot, attempts);
    }
    if (attempts.installed && !retry) return true;
    // Share a two-injection budget between permission-binding recovery and a
    // fresh read's missing-receiver repair; neither can create an endless loop.
    if (attempts.count >= 2) return false;
    const task = (async () => {
      while (attempts.count < 2) {
        // The site's agent grant and Chrome's extension host access are separate
        // permissions. An initial blank tab has no HTTP host to confirm; a blank
        // child may inherit its live parent's access. Never prompt here.
        let frame;
        // Chrome's error page in a child frame has no page or input to
        // observe, and never will. Record it so its frame does not make the
        // rest of the tab unreadable.
        const noteErrorDocument = error => {
          if (frameId !== 0 && documentId && isErrorDocument(frame, error)) record.errorDocuments.set(frameId, documentId);
        };
        let allowed = false;
        let documentKind = "other";
        try {
          const frames = await bounded(this.chrome.webNavigation.getAllFrames({ tabId }), "dispatch");
          frame = frames?.find(frame => frame.frameId === frameId);
          if (!frame || documentId && frame.documentId !== documentId) return false;
          let url = new URL(frame.url);
          documentKind = ["http:", "https:"].includes(url.protocol) ? "http" : url.href === "about:blank" ? "blank" : "other";
          let authority = frame;
          const seen = new Set();
          while (["about:blank", "about:srcdoc"].includes(url.href) && authority.parentFrameId >= 0 && !seen.has(authority.frameId)) {
            seen.add(authority.frameId);
            authority = frames.find(parent => parent.frameId === authority.parentFrameId);
            if (!authority) break;
            url = new URL(authority.url);
          }
          if (["http:", "https:"].includes(url.protocol)) allowed = await bounded(this.chrome.permissions.contains({ origins: [`${url.protocol}//${url.hostname}/*`] }), "dispatch");
        } catch { /* Unknown host access cannot authorize injection. */ }
        probeReadDiagnostic("observer_access", { tabId, frameId, documentKind, allowed, attempt: attempts.count });
        noteErrorDocument();
        if (!allowed) { markUnavailable(record, "host_access_unavailable"); return false; }
        await this.tabs.eligible(tabId, member);
        if (this.records.get(tabId) !== record || record.installAttempts.get(slot) !== attempts) return false;
        attempts.count += 1;
        try {
          const target = documentId ? { tabId, documentIds: [documentId] } : { tabId, frameIds: [frameId] };
          await bounded(this.chrome.scripting.executeScript({ target, files: ["sentinel.js"], world: "ISOLATED", injectImmediately: true }), "dispatch");
          await this.tabs.eligible(tabId, member);
          if (this.records.get(tabId) !== record || record.installAttempts.get(slot) !== attempts) return false;
          attempts.installed = true;
          attempts.installedAt = Date.now();
          return true;
        } catch (error) {
          noteErrorDocument(error);
          if (record.installAttempts.get(slot) === attempts) markUnavailable(record, problemForMessage(diagnosticReason(error)));
          // A late injection may finish after withdrawal's first disable. This
          // release-only cleanup targets that document and reads no page state.
          if (!this.tabs.tabs.has(tabId)) {
            await bounded(this.chrome.tabs.sendMessage(tabId, { kind: "agent-sentinel", operation: "disable" }, documentId ? { documentId } : { frameId }), "cancel").catch(() => {});
          }
          probeReadDiagnostic("observer_install_failed", { tabId, frameId, step: "observer_install", reason: diagnosticReason(error), errorMessage: diagnosticErrorMessage(error), continuity: record.continuity });
          if (diagnosticReason(error) !== "host_permission_missing" || attempts.count >= 2 || this.tabs.tabs.get(tabId) !== member) return false;
          // Chrome may acknowledge host access before its document binding is
          // ready. Reconfirm the same document/access before one bounded retry.
          await new Promise(resolve => setTimeout(resolve, 25));
        }
      }
      return false;
    })();
    installing.set(key, task);
    try { return await task; }
    finally { installing.delete(key); }
  }

  async committed(tabId, frameId, documentId) {
    const member = this.tabs.tabs.get(tabId);
    await this.tabs.eligible(tabId, member);
    if (this.tabs.tabs.get(tabId) !== member) return false;
    const record = this.record(tabId);
    if (documentId) {
      let frames;
      try { frames = await bounded(this.chrome.webNavigation.getAllFrames({ tabId }), "dispatch"); }
      catch { markUnavailable(record, "frame_list_unavailable"); return false; }
      const live = frames?.find(frame => frame.frameId === frameId);
      if (live?.documentId && live.documentId !== documentId) return false;
    }
    if (this.tabs.tabs.get(tabId) !== member) return false;
    // A delayed commit event for the exact document already sampled must not
    // invalidate the successful read that confirmed its observer.
    if (documentId && record.available && !record.coverageLost && record.confirmedDocuments.get(frameId) === documentId) {
      probeReadDiagnostic("observer_commit", { tabId, frameId, invalidated: false, continuity: record.continuity });
      return this.install(tabId, frameId, documentId, false, member);
    }
    record.navigationGeneration += 1;
    markUnavailable(record, "document_changed");
    // Coverage is tab-wide: a new child document invalidates the saved read,
    // but only that child's receiver is installed. The parent is not disabled.
    probeReadDiagnostic("observer_commit", { tabId, frameId, invalidated: true, continuity: record.continuity });
    if (!documentId) record.installAttempts.delete(frameId);
    return this.install(tabId, frameId, documentId, false, member);
  }

  async check(tabId, expected, continuity) {
    const actual = await this.sample(tabId, "input_check");
    if (Number.isSafeInteger(continuity) && this.record(tabId).continuity !== continuity) throw observerUnavailable();
    if (!Number.isSafeInteger(expected) || actual !== expected) throw this.moved(tabId);
  }

  async disable(tabId) {
    this.forget(tabId);
    await this.chrome.tabs.sendMessage(tabId, { kind: "agent-sentinel", operation: "disable" }).catch(() => {});
  }
}
