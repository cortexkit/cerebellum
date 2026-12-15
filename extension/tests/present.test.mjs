import assert from "node:assert/strict";
import { test } from "node:test";
import { setup } from "./harness.mjs";

test("only an explicit present on a claimed member activates the tab and focuses its window", async () => {
  const f = await setup();
  f.chrome.allowPopupRecovery = true;
  const plan = { version: 2, action: "present", tab: f.record.handle };
  const fronted = () => f.chrome.calls.filter(([name]) => name === "restoreTab" || name === "restoreWindow");
  await f.fresh();
  await assert.rejects(f.run(plan, { channel: 3, epoch: 1 }), { reason: "tab_not_claimed" });
  assert.deepEqual(fronted(), []);
  const attaches = f.chrome.calls.filter(([name]) => name === "attach").length;
  assert.deepEqual(await f.run(plan), { tab: plan.tab, connection_epoch: 50 });
  assert.deepEqual(fronted(), [["restoreTab", 2, { active: true }], ["restoreWindow", 3, { focused: true }]]);
  assert.equal(f.chrome.calls.filter(([name]) => name === "attach").length, attaches);
  f.chrome.tabData.get(2).groupId = -1;
  await assert.rejects(f.run(plan), { reason: "tab_not_in_agent_group" });
  assert.equal(fronted().length, 2);
});
