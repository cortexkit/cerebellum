// Copied into the disposable Windows extension. No Chrome calls or awaits here:
// the trace must not put another asynchronous step between a guard and dispatch.
let click;
const limit = 16;
const offset = (at, base) => Math.round((at - base) * 1000) / 1000;
const mouse = (method, params, type) => method === "Input.dispatchMouseEvent" && params?.type === type;
const append = (trace, key, value) => {
  if (trace[key].length === limit) {
    trace.omitted++;
    // Keep the latest events leading to the refusal, not a later burst from cleanup.
    if (key !== "events" || trace.refused) return;
    trace.events.shift();
  }
  trace[key].push(value);
};

export const popupEpochTrace = {
  // The renderer reads its clock while answering a request from the worker.
  // If both clocks agree, that timestamp must fall inside the round trip.
  sample(tabId, before, observed, after) {
    if (click?.state.tabId !== tabId || ![before, observed, after].every(Number.isFinite)) return;
    const bracket = click.evidence.bracket ??= { count: 0, early: 0, late: 0, min_to_observer_ms: null, min_from_observer_ms: null };
    const to = offset(observed, before);
    const from = offset(after, observed);
    bracket.count++;
    if (to < 0) bracket.early++;
    if (from < 0) bracket.late++;
    bracket.min_to_observer_ms = Math.min(bracket.min_to_observer_ms ?? Infinity, to);
    bracket.min_from_observer_ms = Math.min(bracket.min_from_observer_ms ?? Infinity, from);
  },

  begin(state, now) {
    const [press, release, wait, ...rest] = state.plan.commands;
    if (!state.plan.navigation_guard || rest.length || (wait && wait.method !== "Extension.wait")
        || !mouse(press?.method, press?.params, "mousePressed")
        || !mouse(release?.method, release?.params, "mouseReleased")) return;
    click = { state, now, start: now(), initialWindow: state.actionWindow,
      phase: "before_commands", evidence: { events: [], dispatches: [], omitted: 0 } };
    // Keep only the timing evidence, not the command state. Successful cases
    // show how close a real press can land to the observer's time boundary.
    const history = globalThis.__ckFixturePopupEvidence ??= [];
    if (history.length < limit) history.push(click.evidence);
  },

  phase(state, phase) {
    if (click?.state === state) click.phase = phase;
  },

  event(tabId, code, at, actions, disposition) {
    if (click?.state.tabId !== tabId) return;
    const window = action => [offset(action.start, at), action.end === null ? null : offset(action.end, at)];
    const ownWindows = new Set([click.initialWindow, click.state.actionWindow]);
    append(click.evidence, "events", {
      code, disposition, at_ms: offset(at, click.start),
      // Start/end offsets are relative to the event, not to message delivery.
      windows_ms: actions.slice(-4).map(window), omitted_windows: Math.max(0, actions.length - 4),
      pruned_windows_ms: [...ownWindows].filter(action => action && !actions.includes(action)).map(window),
    });
  },

  dispatch(state, method, params, releaseCode) {
    if (click?.state !== state) return;
    const code = mouse(method, params, "mousePressed") ? "press" : mouse(method, params, "mouseReleased") ? releaseCode : null;
    if (code) append(click.evidence, "dispatches", { code, at_ms: offset(click.now(), click.start) });
  },

  refusal(error, tabId, stage, cause, groupChecks = 0) {
    if (click?.state.tabId === tabId && error.reason === "interaction_epoch_changed") {
      click.evidence.refused = { phase: click.phase, stage, cause: cause ?? "none", group_checks: groupChecks,
        at_ms: offset(click.now(), click.start) };
    }
    return error;
  },

  report(state) {
    return click && click.state === state && click.evidence.refused ? click.evidence : null;
  },
};
