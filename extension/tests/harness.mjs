import { AgentTabs } from "../tabs.mjs";
import { InteractionEpochs } from "../epochs.mjs";
import { Agent } from "../agent.mjs";
import { NavigationBlock } from "../navigation-guard.mjs";
import { fakeChrome } from "./fake-chrome.mjs";

export const route = { channel: 2, epoch: 1 };
export const read = { method: "Accessibility.getFullAXTree", params: {} };
export const press = { method: "Input.dispatchMouseEvent", params: { type: "mousePressed", x: 10, y: 20, button: "left", clickCount: 1 } };
export const release = { method: "Input.dispatchMouseEvent", params: { type: "mouseReleased", x: 10, y: 20, button: "left", clickCount: 1 } };
// A plan's navigation_guard. Most tests need no difference between loading a
// page and acting on it, so both levels allow the same sites unless given.
export function guardPolicy({ origins = ["https://example.com"], domains = [], public_sites, load, action, settle = { ms: 250, quiet_ms: 60 } } = {}) {
  const same = { origins, domains, ...(public_sites ? { public_sites: true } : {}) };
  return { load: load ?? same, action: action ?? same, ...(public_sites ? { public_sites } : {}), settle, fail_closed_on_cancel: true, guard_popups: true };
}
export async function setup(options) {
  const chrome = fakeChrome(options);
  let agent;
  const tabs = new AgentTabs(chrome, (id, record) => agent?.withdraw(id, record), id => epochs.install(id),
    (removedId, record, addedId) => agent?.replace(addedId, removedId, record));
  await tabs.ready;
  const epochs = new InteractionEpochs(chrome, tabs);
  agent = new Agent(chrome, tabs, epochs);
  agent.connect(50);
  const record = await tabs.join(2, "handed");
  await epochs.install(2);
  const claim = await agent.prepare(route, { version: 2, action: "claim_tab", tab: record.handle }, 50);
  await agent.execute(claim);
  await agent.finish(claim);
  const run = async (plan, owner = route) => {
    const state = await agent.prepare(owner, plan, agent.connectionEpoch);
    try {
      try { return await agent.execute(state); } finally { await agent.finish(state); }
    } catch (error) {
      if (!(error instanceof NavigationBlock)) throw error;
      await error.verifyCustody();
      throw error.report();
    }
  };
  const cdp = commands => ({ version: 2, action: "cdp", tab: record.handle, commands, ...(agent.baselines.has(2) ? { observer_continuity: agent.baselines.get(2).continuity } : {}) });
  const fresh = () => run(cdp([read]));
  const input = epoch => ({ ...cdp([press, release]), interaction_epoch: epoch });
  return { chrome, tabs, epochs, agent, record, run, cdp, fresh, input };
}

export const turn = () => new Promise(resolve => setImmediate(resolve));
