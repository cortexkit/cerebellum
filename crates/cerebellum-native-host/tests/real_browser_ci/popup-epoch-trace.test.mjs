import assert from "node:assert/strict";
import { test } from "node:test";
import { popupEpochTrace } from "../popup-epoch-trace.mjs";
import { route, setup } from "./harness.mjs";

const policy = { origins: ["https://example.com"], domains: [], settle: { ms: 250, quiet_ms: 1 }, fail_closed_on_cancel: true, guard_popups: true };

test("the renderer's reply timestamp lies between send and receive only on a common clock", () => {
  const state = { tabId: 7, plan: { navigation_guard: policy, commands: ["mousePressed", "mouseReleased"].map(type => ({ method: "Input.dispatchMouseEvent", params: { type } })) } };
  popupEpochTrace.begin(state, () => 1);
  popupEpochTrace.sample(8, 11, 0, 12);
  popupEpochTrace.sample(7, 11, 11, 12);
  popupEpochTrace.sample(7, 14, 14.5, 14.5);
  popupEpochTrace.sample(7, 16, 15.75, 16.25);
  popupEpochTrace.sample(7, 20, 21, 20.25);
  assert.deepEqual(globalThis.__ckFixturePopupEvidence.at(-1).bracket, {
    count: 4, early: 1, late: 1, min_to_observer_ms: -0.25, min_from_observer_ms: -0.75,
  });
});

function withoutBracket(state) {
  const { bracket, ...rest } = popupEpochTrace.report(state);
  assert.ok(bracket.count > 0);
  assert.deepEqual([bracket.early, bracket.late], [0, 0]);
  return rest;
}

async function clickPlan(t) {
  const f = await setup();
  let now = 1000;
  f.chrome.now = f.epochs.now = () => now;
  f.chrome.tabData.get(2).status = "complete";
  const epoch = (await f.fresh()).interaction_epoch;
  const state = await f.agent.prepare(route, { ...f.input(epoch), navigation_guard: policy }, 50);
  t.after(async () => {
    await f.agent.finish(state);
    await f.agent.popupNavigationRules.active?.close();
  });
  const send = f.chrome.debugger.sendCommand;
  f.sendMouse = effect => {
    f.chrome.debugger.sendCommand = (target, method, params) => {
      if (method === "Input.dispatchMouseEvent") effect(params.type);
      return send(target, method, params);
    };
  };
  f.inputAt = (at, type) => {
    f.chrome.now = () => at;
    f.chrome.input(2, { type });
    f.chrome.now = f.epochs.now;
  };
  f.advanceTo = at => { now = at; };
  return { f, state };
}

test("pre-release epoch refusal records a counted press and a covered cleanup click", async t => {
  const { f, state } = await clickPlan(t);
  f.sendMouse(type => {
    if (type === "mousePressed") {
      f.advanceTo(1001);
      // Simulate renderer time landing just before the extension's dispatch window.
      f.inputAt(999.5, "pointerdown");
    } else {
      f.advanceTo(1002);
      f.inputAt(1002, "click");
      f.epochs.accept(2, 0, f.chrome.observations.get("2:0"));
      state.navigationNetwork.quiet = () => -Infinity;
    }
  });
  await assert.rejects(f.agent.execute(state), {
    reason: "interaction_epoch_changed",
    detail: { remedy: "read again", input_dispatched: true, download_observation: "not_enabled" },
  });
  assert.deepEqual(withoutBracket(state), {
    refused: { phase: "release", stage: "command_sample", cause: "input.pointerdown.main", group_checks: 0, at_ms: 1 },
    dispatches: [{ code: "press", at_ms: 0 }, { code: "cleanup_release", at_ms: 1 }],
    events: [
      { code: "input.pointerdown.main", disposition: "counted", at_ms: -0.5,
        windows_ms: [[0.5, null]], omitted_windows: 0, pruned_windows_ms: [[0.5, 0.5]] },
      { code: "input.click.main", disposition: "covered", at_ms: 2,
        windows_ms: [[-2, null]], omitted_windows: 0, pruned_windows_ms: [[-2, -2]] },
    ],
    omitted: 0,
  });
});

test("post-plan refusal distinguishes ordinary release and events at the exclusive window end", async t => {
  const { f, state } = await clickPlan(t);
  f.sendMouse(type => {
    if (type === "mouseReleased") {
      f.advanceTo(1002);
      state.navigationNetwork.quiet = () => -Infinity;
    }
  });
  const finish = f.agent.finishNavigation.bind(f.agent);
  f.agent.finishNavigation = async (...args) => {
    await finish(...args);
    if (f.chrome.observations.get("2:0").sequence) return;
    for (let i = 0; i < 20; i++) f.inputAt(1002, i === 19 ? "pointerup" : "click");
  };
  await assert.rejects(f.agent.execute(state), { reason: "interaction_epoch_changed" });
  const { refused, events, dispatches, omitted } = popupEpochTrace.report(state);
  assert.deepEqual(refused, { phase: "post_plan", stage: "post_plan_epoch", cause: "input.pointerup.main", group_checks: 0, at_ms: 2 });
  assert.deepEqual(dispatches, [{ code: "press", at_ms: 0 }, { code: "ordinary_release", at_ms: 0 }]);
  assert.deepEqual(events.at(-1), { code: "input.pointerup.main", disposition: "counted", at_ms: 2,
    windows_ms: [[-2, 0]], omitted_windows: 0, pruned_windows_ms: [[-2, -2]] });
  assert.equal(events.length, 16);
  assert.equal(omitted, 4);
});

test("membership hint churn reports its stage without inventing an interaction event", async t => {
  const { f, state } = await clickPlan(t);
  const query = f.chrome.tabs.query;
  f.sendMouse(type => {
    if (type !== "mousePressed") return;
    state.navigationNetwork.quiet = () => -Infinity;
    f.chrome.tabs.query = async options => {
      if ("groupId" in options) f.tabs.membershipHint();
      return query(options);
    };
  });
  await assert.rejects(f.agent.execute(state), { reason: "interaction_epoch_changed" });
  assert.deepEqual(withoutBracket(state), {
    refused: { phase: "release", stage: "group_hint_recheck", cause: "membership_hint", group_checks: 2, at_ms: 0 },
    dispatches: [{ code: "press", at_ms: 0 }, { code: "cleanup_release", at_ms: 0 }],
    events: [],
    omitted: 0,
  });
});
