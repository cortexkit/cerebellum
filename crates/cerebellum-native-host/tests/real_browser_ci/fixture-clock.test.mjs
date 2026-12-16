import assert from "node:assert/strict";
import { test } from "node:test";
import { setup } from "../../../../extension/tests/harness.mjs";
import { measure } from "./fixture-clock.mjs";

test("counts ambiguous events separately from contradictory samples", async () => {
  const f = await setup();
  let time = 10;
  f.epochs.now = () => time;
  f.chrome.now = () => time + 100;
  const stats = measure(f.epochs);
  const initial = await f.epochs.sample(2);
  const action = f.epochs.beginAction(2);
  f.chrome.input(2, {type: "pointerdown"});
  time += 1;
  f.chrome.input(2, {type: "mousedown"});
  assert.equal(await f.epochs.sample(2), initial + 1);
  assert.equal(stats.inputs, 2);
  assert.equal(stats.counted, 1);
  assert.equal(stats.conflicts, 0);
  assert.equal(stats.groups[0].first_minus_start_us, -201);
  assert.equal(stats.groups[0].width_us, 402);
  f.epochs.endAction(action);
  f.chrome.now = () => time + 120;
  await f.epochs.sample(2);
  assert.equal(stats.conflicts, 1);
  assert.equal(stats.samples, 3);
});
