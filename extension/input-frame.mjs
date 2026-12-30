import { bounded, Refusal } from "./errors.mjs";
import { EDIT_TEXT_METHOD } from "./edit-text.mjs";
import { CONFIRM_KEY, CONFIRM_TAB_FOCUS, HAS_FOCUS, LINE_BREAK_FOCUS, RANGE_DOWN_FOCUS, WATCH_KEY } from "./runtime-functions.mjs";
import typeClearState from "./type-clear.mjs";

export async function frameHasFocus(frames, scope, command, backendNodeId) {
  return (await readFrameFocus(frames, scope, command, backendNodeId, HAS_FOCUS)) === true;
}

// Like frameHasFocus, right before a key: also notes where the key arrives.
export async function frameWatchesKey(frames, scope, command, backendNodeId) {
  return (await readFrameFocus(frames, scope, command, backendNodeId, WATCH_KEY)) === true;
}

export async function frameConfirmsKey(frames, scope, command, backendNodeId) {
  return (await readFrameFocus(frames, scope, command, backendNodeId, CONFIRM_KEY)) === true;
}

export async function frameConfirmsTabFocus(frames, scope, command, backendNodeId) {
  return (await readFrameFocus(frames, scope, command, backendNodeId, CONFIRM_TAB_FOCUS)) === true;
}

export function frameLineBreakTarget(frames, scope, command, backendNodeId) {
  return readFrameFocus(frames, scope, command, backendNodeId, LINE_BREAK_FOCUS);
}

export function frameRangeDownFocus(frames, scope, command, backendNodeId) {
  return readFrameFocus(frames, scope, command, backendNodeId, RANGE_DOWN_FOCUS);
}

export function frameTypeClearState(frames, scope, command, backendNodeId, mode = "read") {
  return readFrameFocus(frames, scope, command, backendNodeId, typeClearState.toString(), [{ value: mode }]);
}

async function readFrameFocus(frames, { frame, target }, command, backendNodeId, functionDeclaration, args) {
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
  const reply = await frames.send(target, "Runtime.callFunctionOn", { objectId: object.objectId, functionDeclaration, returnByValue: true, ...(args ? { arguments: args } : {}) });
  return !reply.exceptionDetails && reply.result?.value;
}

export const FOCUS_EMULATION = "Emulation.setFocusEmulationEnabled";
export const FRAME_INPUT_METHODS = new Set(["Input.dispatchMouseEvent", "Input.dispatchKeyEvent"]);
export const isMarkedInput = method => FRAME_INPUT_METHODS.has(method) || method === "Input.insertText" || method === EDIT_TEXT_METHOD;
export const isCharInput = ({ method, params }) => method === "Input.dispatchKeyEvent" && params.type === "char";
export const isNeutralEditorKey = params => params.type === "rawKeyDown" && params.key === "Unidentified"
  && Array.isArray(params.commands) && params.commands.length === 1
  && ["insertTab", "insertLineBreak"].includes(params.commands[0]);
const rangeDownFields = new Set(["type", "key", "code", "windowsVirtualKeyCode", "modifiers"]);
export const isRangeDownKey = ({ method, params }) => method === "Input.dispatchKeyEvent"
  && ["keyDown", "rawKeyDown"].includes(params.type) && params.key === "ArrowDown" && params.code === "ArrowDown"
  && params.windowsVirtualKeyCode === 40 && (params.modifiers ?? 0) === 0
  && Object.keys(params).every(field => rangeDownFields.has(field));

const textEvents = (anchor, inputTypes) => [
  { kind: "beforeinput", target: "focus", anchor, inputTypes },
  { kind: "input", target: "focus", anchor, inputTypes, requiresBeforeInput: true },
];
// In a group of radio buttons an arrow key clicks the next button.
const arrows = ["ArrowDown", "ArrowUp", "ArrowLeft", "ArrowRight"];
const keyboardClick = (anchor, target) => ({ kind: "click", target, anchor, detail: 0 });
const placement = ["insertText"];
const lineBreak = ["insertParagraph", "insertLineBreak"];
const deletion = direction => ["Content", "Word", "SoftLine", "HardLine"].map(unit => `delete${unit}${direction}`);

export function expectedInput(command, point, rangeCanStepDown = false) {
  const { method, params } = command;
  if (method === "Input.insertText") return { expectations: [] };
  if (method === EDIT_TEXT_METHOD) return { expectations: [], edit: true };
  if (method === "Input.dispatchKeyEvent") {
    const { type, code } = params;
    if (isNeutralEditorKey(params)) {
      // Chrome's InsertTab dispatches input directly, without beforeinput.
      const edit = params.commands[0] === "insertTab"
        ? [{ kind: "input", target: "focus", anchor: "keydown", inputTypes: ["insertText"], data: "\t" }]
        : textEvents("keydown", ["insertLineBreak"]);
      return { expectations: [{ kind: "keydown", key: "Unidentified" }, ...edit] };
    }
    if (type === "keyUp" && params.key === "Unidentified" && !code) return { expectations: [{ kind: "keyup", key: "Unidentified" }] };
    const physical = typeof code === "string" && code ? { code } : {};
    if (type === "char") return { expectations: [{ kind: "keypress", ...physical },
      ...textEvents("keypress", params.text === "\r" || params.text === "\n" ? lineBreak : placement)] };
    if (typeof code !== "string" || !code) return { expectations: [] };
    if (type === "keyUp") return code === "Space"
      ? { expectations: [{ kind: "keyup", code }, keyboardClick("keyup", "space")] }
      : { expectations: [{ kind: "keyup", code }] };
    if (type !== "keyDown" && type !== "rawKeyDown") return { expectations: [] };
    const expectations = [{ kind: "keydown", code }];
    const text = type === "keyDown" && !!params.text;
    if (text) expectations.push({ kind: "keypress", code });
    const anchor = text ? "keypress" : "keydown";
    if (code === "Backspace" || code === "Delete") expectations.push(...textEvents("keydown", deletion(code === "Backspace" ? "Backward" : "Forward")));
    else if (code === "Enter") expectations.push(...textEvents(anchor, lineBreak));
    else if (text) expectations.push(...textEvents(anchor, placement));
    if (code === "Enter") expectations.push(keyboardClick(anchor, "enter"));
    if (arrows.includes(code)) expectations.push({ kind: "click", detail: 0, echo: true });
    if (rangeCanStepDown && isRangeDownKey(command)) expectations.push({ kind: "input", target: "range", anchor: "keydown", inputTypes: [null] });
    return { expectations };
  }
  if (!point) return { expectations: [] };
  const { type, clickCount } = params;
  const position = { x: Math.round(point.x), y: Math.round(point.y) };
  if (type === "mouseWheel") return { expectations: [{ kind: "wheel", ...position }] };
  const button = ["left", "middle", "right"].indexOf(params.button);
  if (button < 0) return { expectations: [] };
  let kinds = [];
  if (type === "mousePressed") kinds = ["pointerdown", "mousedown"];
  if (type === "mouseReleased") {
    kinds = ["pointerup", "mouseup"];
    if (button === 0 && (clickCount === 1 || clickCount === 2)) kinds.push("click");
  }
  const expectations = kinds.map(kind => ({ kind, button, ...position }));
  // A click on a label also clicks its control, with the same time and point.
  if (type === "mouseReleased" && button === 0 && clickCount === 1) expectations.push({ kind: "click", button, ...position, echo: true });
  if (type === "mouseReleased" && button === 0 && clickCount === 2) expectations.push({ kind: "dblclick", button, ...position, anchor: "click", target: "anchor" });
  return { expectations, ...(expectations.length && { pageEdits: true }) };
}

// Chrome applies browser zoom to the command as it enters the widget and
// removes layout zoom when exposing DOM client coordinates. Both sides here
// are CSS pixels, not device pixels: multiplying by DPR would scale twice.
// Pinch zoom and a shifted visual viewport do not share that coordinate origin.
export function cssInputPoint(metrics, params) {
  const viewport = metrics.cssVisualViewport;
  return viewport?.scale === 1 && viewport.offsetX === 0 && viewport.offsetY === 0
    && [params.x, params.y].every(Number.isFinite) ? { x: params.x, y: params.y } : null;
}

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

const notReady = () => new Refusal("viewport_not_ready", "The tab has not drawn its page yet, so input would be lost. Take a snapshot, then act on it. If it happens again, ask the person to bring the tab to the front, or use present.");

const ONE_PIXEL = { format: "jpeg", quality: 1, clip: { x: 0, y: 0, width: 1, height: 1, scale: 1 } };

// Chrome draws a page that loaded in a background tab only seconds after focus
// emulation starts, and one that keeps changing not at all (measured with 156 and
// 159). A picture makes it draw within a tenth of a second. It has to come before the
// emulation: after it, the picture itself can take 15 seconds. Nobody reads this one.
export async function drawBeforeFocus(chrome, tabId, target, frame, guard) {
  try {
    await requirePaintedFrame(chrome, target, frame, guard, false);
    return;
  } catch (error) {
    if (!(error instanceof Refusal) || error.reason !== "viewport_not_ready") throw error;
  }
  await guard();
  // Whether it worked shows when the emulation is on and the page has to be drawn.
  await bounded(chrome.debugger.sendCommand({ tabId }, "Page.captureScreenshot", ONE_PIXEL), "reply", 1000).catch(() => {});
}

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
      if (current?.id !== root.id || current?.loaderId !== root.loaderId) throw new Refusal("frame_stale");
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
