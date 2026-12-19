import assert from "node:assert/strict";
import { test } from "node:test";
import { AgentTabs } from "../tabs.mjs";
import { route, setup } from "./harness.mjs";

const SHORT = /^t-[a-z2-7]{6}$/;
const ALPHABET = "abcdefghijklmnopqrstuvwxyz234567";

// The random bytes that mint `handle`, for scripting a draw.
const bytesOf = handle => Array.from(handle.slice(2), char => ALPHABET.indexOf(char));

// Each draw takes the next scripted handle's bytes.
function script(tabs, ...handles) {
  tabs.randomBytes = bytes => {
    assert.ok(handles.length, "an unscripted draw");
    bytes.set(bytesOf(handles.shift()));
    return bytes;
  };
}

test("tab handles are t- and six base32 characters", async () => {
  const f = await setup();
  assert.match(f.record.handle, SHORT);
  const opened = await f.tabs.open();
  assert.match(opened.handle, SHORT);
  assert.deepEqual((await f.tabs.list()).map(tab => SHORT.test(tab.tab)), [true, true]);
});

test("a draw equal to a current tab's handle is drawn again", async () => {
  const f = await setup();
  script(f.tabs, f.record.handle, "t-abcdef");
  const joined = await f.tabs.join(1, "handed");
  assert.equal(joined.handle, "t-abcdef");
});

test("a re-minted handle never repeats one a tab held before", async () => {
  const f = await setup();
  script(f.tabs, "t-aaaaaa");
  // An agent-opened tab is claimed by the route that opened it.
  const open = await f.agent.prepare(route, { version: 2, action: "open_tab" }, 50);
  const opened = await f.agent.execute(open);
  await f.agent.finish(open);
  assert.equal(opened.tab, "t-aaaaaa");
  const tabId = [...f.tabs.tabs].find(([, record]) => record.handle === opened.tab)[0];
  // Closing the route rotates the opened tab's handle. The first draw repeats
  // its retired handle and the second the handed tab's current one.
  script(f.tabs, "t-aaaaaa", f.record.handle, "t-bbbbbb");
  await f.agent.release(`${route.channel}:${route.epoch}`);
  assert.equal(f.tabs.tabs.get(tabId).handle, "t-bbbbbb");
  // A later tab cannot take the retired handle either.
  script(f.tabs, "t-aaaaaa", "t-cccccc");
  assert.equal((await f.tabs.join(1, "handed")).handle, "t-cccccc");
});

test("a restarted worker never mints a handle its predecessor issued", async () => {
  const f = await setup();
  const restarted = new AgentTabs(f.chrome);
  // The restore draws after reading storage, so scripting here is in time.
  script(restarted, f.record.handle, "t-dddddd");
  await restarted.ready;
  assert.deepEqual((await restarted.list()).map(tab => tab.tab), ["t-dddddd"]);
});

test("handed tabs restored from an older extension's session get short handles", async () => {
  const f = await setup();
  // Revision 34 and earlier kept only the group and its tab kinds in the
  // session, and minted UUID handles that were never stored.
  await f.chrome.storage.session.set({ agentHandles: undefined });
  const restarted = new AgentTabs(f.chrome);
  await restarted.ready;
  const tabs = await restarted.list();
  assert.equal(tabs.length, 1);
  assert.match(tabs[0].tab, SHORT);
});
