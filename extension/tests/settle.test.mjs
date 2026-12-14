import assert from "node:assert/strict";
import { test } from "node:test";
import { classifyCommand } from "../commands.mjs";
import { settlePage } from "../settle.mjs";

const target = { tabId: 7 };

function fixture(status) {
  const listeners = new Set();
  const calls = [];
  const chrome = {
    debugger: {
      onEvent: {
        addListener: listener => listeners.add(listener),
        removeListener: listener => listeners.delete(listener),
      },
      async sendCommand(target, method) { calls.push([target, method]); },
    },
    tabs: { async get() { return { status }; } },
  };
  const emit = (source, method, params) => {
    for (const listener of listeners) listener(source, method, params);
  };
  return { chrome, listeners, calls, emit };
}

test("settle is a bounded read for the top-level claimed tab", () => {
  const command = { method: "Extension.settle", params: { ms: 1000, quiet_ms: 500 } };
  assert.equal(classifyCommand(command), "read");
  assert.throws(() => classifyCommand({ ...command, frame_id: "child" }), { reason: "invalid_command" });
  assert.throws(() => classifyCommand({ ...command, params: { ms: 31000, quiet_ms: 500 } }), { reason: "invalid_command" });
});

test("settle waits for a complete tab and ignores another tab's network events", async () => {
  const f = fixture("complete");
  const result = settlePage(f.chrome, target, { ms: 300, quiet_ms: 5 }, async () => {});
  for (const requestId of ["foreign-1", "foreign-2"]) {
    f.emit({ tabId: 8 }, "Network.requestWillBeSent", { requestId });
  }
  assert.deepEqual(await result, { settled: true });
  assert.deepEqual(f.calls, [[target, "Network.enable"]]);
  assert.equal(f.listeners.size, 0);
});

test("a loading tab and a busy network both report an unconfirmed settle at the limit", async () => {
  const loading = fixture("loading");
  assert.deepEqual(await settlePage(loading.chrome, target, { ms: 40, quiet_ms: 5 }, async () => {}), { settled: false });
  const loaded = fixture("complete");
  const result = settlePage(loaded.chrome, target, { ms: 40, quiet_ms: 5 }, async () => {});
  for (const requestId of ["one", "two"]) {
    loaded.emit(target, "Network.requestWillBeSent", { requestId });
  }
  assert.deepEqual(await result, { settled: false });
  assert.equal(loaded.listeners.size, 0);
});
