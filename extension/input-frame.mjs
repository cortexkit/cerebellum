import { bounded, Refusal } from "./errors.mjs";
import { CONFIRM_TAB_FOCUS, HAS_FOCUS } from "./runtime-functions.mjs";

export function frameHasFocus(frames, scope, command, backendNodeId) {
  return readFrameFocus(frames, scope, command, backendNodeId, HAS_FOCUS);
}

export function frameConfirmsTabFocus(frames, scope, command, backendNodeId) {
  return readFrameFocus(frames, scope, command, backendNodeId, CONFIRM_TAB_FOCUS);
}

async function readFrameFocus(frames, { frame, target }, command, backendNodeId, functionDeclaration) {
  // Resolve the node in the isolated world so the focus check reads Chrome's
  // DOM state, not JavaScript wrappers supplied by the page.
  await frames.send(target, "Runtime.enable");
  const { executionContextId } = await frames.send(target, "Page.createIsolatedWorld", { frameId: frame.frame_id, worldName: "cerebellum-input-focus" });
  if (!Number.isSafeInteger(executionContextId) || executionContextId <= 0) return false;
  const { object } = await frames.send(target, "DOM.resolveNode", { backendNodeId, executionContextId });
  if (typeof object?.objectId !== "string" || !object.objectId) return false;
  // Creating the world and resolving the node took several Chrome calls.
  // Confirm the frame is still the expected document before the final sample.
  await frames.resolve(command);
  const reply = await frames.send(target, "Runtime.callFunctionOn", { objectId: object.objectId, functionDeclaration, returnByValue: true });
  return !reply.exceptionDetails && reply.result?.value === true;
}

export const FOCUS_EMULATION = "Emulation.setFocusEmulationEnabled";
export const FRAME_INPUT_METHODS = new Set(["Input.dispatchMouseEvent", "Input.dispatchKeyEvent"]);
const HAS_PAINT = 'performance.getEntriesByName("first-paint", "paint").length > 0';
// Chrome publishes this entry from presentation feedback, after RAF callbacks
// and rendering work. Check the buffered entry too, so already drawn pages
// do not need to produce an extra frame merely to receive input.
const WAIT_FOR_PAINT = `(${HAS_PAINT}) || new Promise(resolve => {
  const finish = ready => { observer.disconnect(); clearTimeout(timer); resolve(ready); };
  const observer = new PerformanceObserver(entries => {
    if (entries.getEntries().some(entry => entry.name === "first-paint")) finish(true);
  });
  const timer = setTimeout(() => finish(false), 1000);
  observer.observe({type:"paint", buffered:true});
})`;

const notReady = () => new Refusal("viewport_not_ready", "The tab has not drawn a frame yet, so input would be lost. Take a fresh read and retry, or ask the person to show the tab.");

export async function requirePaintedFrame(chrome, target, frame, guard, wait) {
  let live = true;
  const send = async (method, params) => {
    await guard();
    if (!live) throw notReady();
    return chrome.debugger.sendCommand(target, method, params);
  };
  const check = async () => {
    const root = !frame ? (await send("Page.getFrameTree", {})).frameTree?.frame : null;
    const frameId = frame?.frame_id ?? root?.id;
    if (!frameId || (!frame && !root?.loaderId)) throw notReady();
    // This fixed expression belongs to the adapter, not its caller or the page.
    const { executionContextId } = await send("Page.createIsolatedWorld", { frameId, worldName: "cerebellum-input-paint" });
    if (!Number.isSafeInteger(executionContextId) || executionContextId <= 0) throw notReady();
    const reply = await send("Runtime.evaluate", { contextId: executionContextId, expression: wait ? WAIT_FOR_PAINT : HAS_PAINT, awaitPromise: wait, returnByValue: true });
    if (reply.exceptionDetails || reply.result?.value !== true) throw notReady();
    if (root) {
      const current = (await send("Page.getFrameTree", {})).frameTree?.frame;
      if (current?.id !== root.id || current?.loaderId !== root.loaderId) throw new Refusal("frame_stale", "read again");
    }
  };
  try {
    await bounded(check(), "reply", wait ? 1000 : 250);
  } catch (error) {
    if (error instanceof Refusal && error.reason !== "reply_deadline") throw error;
    throw notReady();
  } finally {
    live = false;
  }
}
