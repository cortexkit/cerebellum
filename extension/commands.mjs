import { Refusal } from "./errors.mjs";
import { EDIT_TEXT_METHOD, validEditText } from "./edit-text.mjs";
import { RUNTIME_FUNCTION_SHA256 } from "./runtime-functions.mjs";

// Keep this a method allowlist, not a domain allowlist: Page.bringToFront,
// Runtime.runIfWaitingForDebugger and browser-wide target commands have very
// different authority from a read of a claimed tab's document.
const READ_METHODS = new Set([
  "Page.getNavigationHistory", "Page.getFrameTree", "Page.captureScreenshot", "Page.getLayoutMetrics",
  "Accessibility.enable", "Accessibility.getFullAXTree",
  "DOM.enable", "DOM.getFlattenedDocument", "DOM.getOuterHTML", "DOM.getContentQuads", "DOM.getNodeForLocation", "DOM.resolveNode", "DOM.getFrameOwner",
  "Runtime.enable",
]);
// Rust uses terminal-read-only-methods.json to decide whether a request may
// have changed the page, including when it times out or loses its reply.
// Debugger enables configure only this action's debugger; frame-owner, HTML,
// quad and hit-test queries only observe the page, so they are listed there.
// Unlisted methods count as mutations.
const INPUT_METHODS = new Set(["Input.dispatchMouseEvent", "Input.dispatchKeyEvent", "Input.insertText", "DOM.focus", "DOM.scrollIntoViewIfNeeded"]);
export const NATIVE_SELECT_METHOD = "Extension.chooseNativeOption";
export const FRAME_RECTS_METHOD = "Extension.frameRects";
export const HAS_FOCUS_METHOD = "Extension.hasFocus";
export const TYPE_CLEAR_STATE_METHOD = "Extension.typeClearState";
export const PREPARE_TYPE_CLEAR_METHOD = "Extension.prepareTypeClear";

export function classifyCommand(command, boundNativeSelect = true, revision45 = true, revision46 = true) {
  if (!command || typeof command.method !== "string" || !command.params || typeof command.params !== "object" || Array.isArray(command.params)) throw new Refusal("invalid_command");
  if (command.method === "Extension.wait") {
    if (Object.keys(command.params).length !== 1 || !Number.isSafeInteger(command.params.ms) || command.params.ms < 0 || command.params.ms > 2000) throw new Refusal("invalid_command");
    return "wait";
  }
  if (command.method === "Extension.settle") {
    const { ms, quiet_ms } = command.params;
    if (command.frame_id || Object.keys(command.params).length !== 2 || !Number.isSafeInteger(ms) || ms < 0 || ms > 30000 || !Number.isSafeInteger(quiet_ms) || quiet_ms < 1 || quiet_ms > 2000) throw new Refusal("invalid_command");
    return "read";
  }
  if (command.method === FRAME_RECTS_METHOD) {
    const { frames, hidden } = command.params;
    const id = value => typeof value === "string" && value.length > 0 && value.length <= 256;
    if (command.frame_id || Object.keys(command.params).length !== 2 || !Array.isArray(frames) || !frames.length || frames.length > 256 || !Array.isArray(hidden) || hidden.length >= frames.length
        || !frames.every(pair => Array.isArray(pair) && pair.length === 2 && pair.every(id)) || !hidden.every(id)) throw new Refusal("invalid_command");
    return "read";
  }
  if ([NATIVE_SELECT_METHOD, HAS_FOCUS_METHOD, TYPE_CLEAR_STATE_METHOD, PREPARE_TYPE_CLEAR_METHOD].includes(command.method)) {
    const read = command.method === HAS_FOCUS_METHOD || command.method === TYPE_CLEAR_STATE_METHOD;
    const needsSelect = boundNativeSelect && command.method === NATIVE_SELECT_METHOD;
    const needsLabel = needsSelect && revision45;
    const { backendNodeId, selectBackendNodeId, optionLabel } = command.params;
    const nodeId = id => Number.isSafeInteger(id) && id > 0;
    if (!command.frame_id || !command.loader_id || !command.session_id || Object.keys(command.params).length !== (needsLabel ? 3 : needsSelect ? 2 : 1)
        || !nodeId(backendNodeId) || needsLabel && typeof optionLabel !== "string"
        || (needsSelect && (!nodeId(selectBackendNodeId) || backendNodeId === selectBackendNodeId))) {
      throw new Refusal("invalid_command");
    }
    return read ? "read" : "input";
  }
  // An older contract has no such method, so it is refused below like any other.
  if (revision46 && command.method === EDIT_TEXT_METHOD) {
    if (!validEditText(command)) throw new Refusal("invalid_command");
    return "input";
  }
  const objectId = command.params.objectId;
  const validObjectId = typeof objectId === "string" && objectId.length > 0 || objectId && typeof objectId === "object" && Number.isInteger(objectId.$result) && objectId.$result >= 0 && Array.isArray(objectId.path) && Object.keys(objectId).every(key => ["$result", "path"].includes(key));
  if (command.method === "Runtime.callFunctionOn" && validObjectId && typeof command.params.functionDeclaration === "string" && command.params.returnByValue === true && Object.keys(command.params).every(key => ["objectId", "functionDeclaration", "returnByValue"].includes(key))) return "input";
  if (command.method === "Emulation.setFocusEmulationEnabled" && command.params.enabled === true && Object.keys(command.params).length === 1) return "input";
  if (command.method === "DOM.getNodeForLocation" && ![command.params.x, command.params.y].every(Number.isFinite)) throw new Refusal("invalid_command");
  if (command.method === "Input.dispatchMouseEvent" && ("clickTarget" in command.params || command.frame_id && command.params.type === "mousePressed")) {
    const { clickTarget, type, x, y } = command.params;
    const nodeId = id => Number.isSafeInteger(id) && id > 0;
    if (type !== "mousePressed" || !command.frame_id || typeof command.loader_id !== "string" || !command.session_id || ![x, y].every(Number.isFinite)
      || !clickTarget || Object.keys(clickTarget).some(key => !["backendNodeId", "rowAncestors", "approvedBackendNodeId"].includes(key)) || !nodeId(clickTarget.backendNodeId)
      || "approvedBackendNodeId" in clickTarget && (!revision45 || !nodeId(clickTarget.approvedBackendNodeId))
      || !Array.isArray(clickTarget.rowAncestors) || clickTarget.rowAncestors.length > 64 || !clickTarget.rowAncestors.every(nodeId)) throw new Refusal("invalid_command");
  }
  if (INPUT_METHODS.has(command.method)) return "input";
  if (READ_METHODS.has(command.method)) return "read";
  if (command.method === "Page.navigate") {
    let url;
    try { url = new URL(command.params.url); } catch { throw new Refusal("invalid_navigation"); }
    if (!["http:", "https:"].includes(url.protocol)) throw new Refusal("invalid_navigation");
    return "navigate";
  }
  // Evaluation is intentionally not an arbitrary command escape hatch. The
  // browser adapter must provide a separately reviewed projection vocabulary.
  throw new Refusal("unsupported_cdp_method", undefined, { method: command.method });
}

export async function runtimeDigest(declaration) {
  const bytes = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(declaration));
  return [...new Uint8Array(bytes)].map(byte => byte.toString(16).padStart(2, "0")).join("");
}

export async function verifyRuntime(command, pins = RUNTIME_FUNCTION_SHA256) {
  if (command.method !== "Runtime.callFunctionOn") return;
  classifyCommand(command);
  const digest = await runtimeDigest(command.params.functionDeclaration);
  if (!pins.includes(digest)) throw new Refusal("unsupported_cdp_method", undefined, { method: command.method });
}

export function resolveParams(value, results, depth = 0) {
  if (depth > 64) throw new Refusal("invalid_result_reference");
  if (value && typeof value === "object" && !Array.isArray(value) && "$result" in value) {
    if (Object.keys(value).some(key => !["$result", "path"].includes(key)) || !Number.isInteger(value.$result) || value.$result < 0 || value.$result >= results.length || !Array.isArray(value.path) || value.path.length > 64) throw new Refusal("invalid_result_reference");
    let resolved = results[value.$result].result;
    for (const key of value.path) {
      if ((typeof key !== "string" && !Number.isInteger(key)) || ["__proto__", "constructor", "prototype"].includes(key) || resolved === null || typeof resolved !== "object" || !Object.hasOwn(resolved, key)) throw new Refusal("invalid_result_reference");
      resolved = resolved[key];
    }
    return structuredClone(resolved);
  }
  if (Array.isArray(value)) return value.map(item => resolveParams(item, results, depth + 1));
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, resolveParams(item, results, depth + 1)]));
  return value;
}
