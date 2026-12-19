import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { test } from "node:test";
import vm from "node:vm";

const source = await readFile(new URL("./input-origin-listener.js", import.meta.url), "utf8");

test("the isolated listener reports stamp errors and whether the clearing task ran", async () => {
  const origin = 1_700_000_000_000;
  const listeners = new Map();
  const channelTasks = [];
  const timers = [];
  const world = vm.createContext({
    document: { body: {}, addEventListener() {} },
    addEventListener: (kind, fn) => listeners.set(kind, fn),
    Date: { now: () => origin + 31_002 },
    performance: { now: () => 31_000, timeOrigin: origin },
    MessageChannel: class {
      port1 = {};
      port2 = { postMessage: data => channelTasks.push(() => this.port1.onmessage({ data })) };
    },
    setTimeout: fn => timers.push(fn),
  });
  vm.runInContext(source, world);
  const probe = world.inputOriginProbe;
  const observe = (type, timeStamp) => listeners.get(type)({ type, isTrusted: true, timeStamp });

  probe.prepare({ focus: null, anchorKind: "keydown", referenceStampMs: origin + 1000 });
  observe("keydown", 1000.25);
  observe("beforeinput", 1000.5);
  channelTasks.shift()();
  observe("input", 31_000);
  const pending = probe.collect();
  timers.shift()();
  const { rows, anchorRow, anchorWindowOpen } = await pending;

  assert.equal(anchorRow, 0);
  assert.equal(anchorWindowOpen, false);
  assert.equal(rows[0].startsAnchorWindow, true);
  assert.equal(rows[0].eventEpochMs, origin + 1000.25);
  assert.equal(rows[0].dateMinusPerformanceNowMs, origin + 2);
  assert.equal(rows[0].eventEpochMinusStampMs, 0.25);
  assert.equal(rows[0].markConvertedErrorMs, 2.25);
  assert.equal(rows[0].dateMinusPerformanceNowMinusStampMs, -998);
  assert.equal(rows[0].wallDerivedEventMinusStampMs, 2.25);
  assert.equal(rows[0].withinOneMsOfStamp, true);
  assert.equal(rows[1].beforeMessageChannelClear, true);
  assert.equal(rows[1].beforeAnchorListenerReturn, false);
  assert.equal(rows[2].beforeMessageChannelClear, false);
  assert.equal(rows[2].beforeAnchorListenerReturn, false);
  assert.equal(rows[2].withinOneMsOfStamp, false);
  assert.equal(rows[2].closeToNow, true);
});
