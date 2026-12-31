import { Refusal } from "./errors.mjs";

export const PRACTICE_URL = "https://cortexkit.io/extension-demo";
const origin = new URL(PRACTICE_URL).origin;
const navigation = {
  load: { origins: [origin], domains: [] },
  action: { origins: [origin], domains: [] },
  settle: { ms: 250, quiet_ms: 60 },
  fail_closed_on_cancel: true,
  guard_popups: true,
};
const fixedFields = [["Name", "Lin"], ["City", "Izmir"], ["Number of cups", "3"]];
const check = "Check order";
const answer = "3 cups for Lin in Izmir.";
const pageChanged = () => new Refusal("invalid_plan");
const command = (method, params = {}, scope) => ({ method, params, ...scope });
const focus = scope => command("Emulation.setFocusEmulationEnabled", { enabled: true }, scope);
export const demoPlan = (action, tab) => ({ version: 2, action, tab });

function node(nodes, role, name) {
  const found = nodes.filter(item => !item.ignored && item.role?.value === role && item.name?.value === name);
  if (found.length !== 1 || !Number.isSafeInteger(found[0].backendDOMNodeId) || found[0].backendDOMNodeId <= 0) throw pageChanged();
  return found[0].backendDOMNodeId;
}

// Only node identifiers and points from the main frame's replies can vary.
// No DOM text is turned into a command or sent to the list window.
export async function playDemo(tab, url, run, show) {
  const cdp = (commands, baseline, focusHold) => run({ ...demoPlan("cdp", tab), commands,
    ...(focusHold && { focus_hold: focusHold }), ...(baseline && {
    interaction_epoch: baseline.interaction_epoch,
    observer_continuity: baseline.observer_continuity,
    navigation_guard: navigation,
  }) });
  const call = (method, params, scope) => cdp([command(method, params, scope)]);
  const value = (reply, index = 0) => reply.results?.[index]?.result;
  const frames = await call("Page.getFrameTree");
  const main = frames.frame_mappings?.find(frame => !frame.parent_id);
  if (frames.frame_mappings?.length !== 1 || main?.url !== url || main?.web_navigation_frame_id !== 0
      || main?.session_id !== "root" || main.unreadable_reason || !main.loader_id) throw pageChanged();
  const scope = { frame_id: main.frame_id, loader_id: main.loader_id, session_id: main.session_id };
  const readTree = () => call("Accessibility.getFullAXTree", { frameId: main.frame_id }, scope);
  show({ step: 2 });
  const observed = await readTree();
  const nodes = value(observed)?.nodes;
  if (!observed.observer_available || !Array.isArray(nodes)) throw pageChanged();
  node(nodes, "heading", "Order form");
  if (nodes.filter(item => !item.ignored && item.role?.value === "textbox").length !== 3
      || nodes.filter(item => !item.ignored && item.role?.value === "button").length !== 1) throw pageChanged();
  const fields = fixedFields.map(([name, text]) => [node(nodes, "textbox", name), text]);
  const button = node(nodes, "button", check);
  show({ step: 3, read: true });
  for (const [backendNodeId, text] of fields) {
    await cdp([focus(scope), command("DOM.focus", { backendNodeId }, scope)], observed);
    const written = await cdp([focus(scope), command("Extension.editText", { backendNodeId, text, replace: true }, scope)], observed);
    if (value(written, 1)?.result?.value !== "verified") throw pageChanged();
  }

  show({ step: 4 });
  // Measure after scrolling and keep the attachment until the press: removing
  // the debugger banner in between can change the viewport again.
  const measured = await cdp([
    command("DOM.scrollIntoViewIfNeeded", { backendNodeId: button }, scope),
    command("DOM.getContentQuads", { backendNodeId: button }, scope),
  ], observed, "begin");
  const quads = value(measured, 1)?.quads;
  const quad = quads?.[0];
  if (quad?.length !== 8 || !quad.every(Number.isFinite)) throw pageChanged();
  const midpoint = offset => quad.reduce((sum, n, index) => index % 2 === offset ? sum + n : sum, 0) / 4;
  const mouse = { x: midpoint(0), y: midpoint(1), button: "left", clickCount: 1 };
  await cdp([
    focus(scope),
    command("Input.dispatchMouseEvent", { ...mouse, type: "mousePressed",
      clickTarget: { backendNodeId: button, approvedBackendNodeId: button, rowAncestors: [] } }, scope),
    command("Input.dispatchMouseEvent", { ...mouse, type: "mouseReleased" }, scope),
  ], observed, "end");
  const result = await readTree();
  if (!value(result)?.nodes?.some(item => !item.ignored && item.role?.value === "StaticText" && item.name?.value === answer)) throw pageChanged();
  show({ step: 5, result: true });
}
