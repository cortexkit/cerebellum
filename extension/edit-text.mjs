import checkedEdit from "./checked-edit.mjs";
import { observerUnavailable } from "./epochs.mjs";
import { bounded, Refusal } from "./errors.mjs";

// Enters a whole text at once, from contract 46. The caller names only the field,
// the text and whether it replaces what is there. The function that runs in the
// page, its world and its arguments are the extension's own.
export const EDIT_TEXT_METHOD = "Extension.editText";
// The longest text that the type action accepts.
const MAX_CHARACTERS = 10_000;
// How long Chrome's reports of a frame's worlds may come after its answer.
const CONTEXT_WAIT_MS = 250;
const RESULTS = ["verified", "unsupported", "too_long", "not_writable", "stopped", "unconfirmed"];

export function validEditText({ params, frame_id, loader_id, session_id }) {
  const { backendNodeId, text, replace } = params;
  // Tabs, carriage returns and other controls need keys or another form. A
  // surrogate without its pair can't be sent to Chrome as it is.
  return !!frame_id && !!loader_id && !!session_id && Object.keys(params).length === 3
    && Number.isSafeInteger(backendNodeId) && backendNodeId > 0 && typeof replace === "boolean"
    && typeof text === "string" && text.length > 0 && !/[\0-\x09\x0B-\x1F]/.test(text) && text.isWellFormed()
    && [...text].length <= MAX_CHARACTERS;
}

// Nothing but focus emulation may come before the edit, and nothing after it: no
// result of the plan can choose the field, and no key can repeat the text.
export function validEditPlan({ commands, navigation_guard, interaction_epoch, observer_continuity }, focusEmulation) {
  const [focus, edit] = commands;
  return commands.length === 2 && focus.method === focusEmulation && edit.method === EDIT_TEXT_METHOD && !!navigation_guard
    && Number.isSafeInteger(interaction_epoch) && Number.isSafeInteger(observer_continuity)
    && ["frame_id", "loader_id", "session_id"].every(key => focus[key] === edit[key]);
}

// The JavaScript worlds of the claimed tab's frames that belong to this
// extension's content scripts, as Chrome reports them on one attachment. Only
// Chrome's own fields count: a page can choose the name of a world, but not its
// type or its origin.
export class ExtensionContexts {
  constructor(extensionId) {
    this.origin = `chrome-extension://${extensionId}`;
    this.sessions = new Map();
  }

  note({ sessionId }, method, params) {
    if (method === "Runtime.executionContextsCleared") this.forget(sessionId);
    if (method === "Runtime.executionContextDestroyed") this.sessions.get(sessionId)?.delete(params.executionContextId);
    if (method !== "Runtime.executionContextCreated") return;
    const { id, origin, auxData } = params.context ?? {};
    if (!Number.isSafeInteger(id) || id <= 0 || auxData?.type !== "isolated" || auxData.isDefault !== false
        || typeof auxData.frameId !== "string" || origin !== this.origin && origin !== `${this.origin}/`) return;
    if (!this.sessions.has(sessionId)) this.sessions.set(sessionId, new Map());
    this.sessions.get(sessionId).set(id, auxData.frameId);
  }

  forget(sessionId) { this.sessions.delete(sessionId); }
  clear() { this.sessions.clear(); }

  // The world of one frame. None yet gives undefined; several can't be told apart.
  find({ sessionId }, frameId) {
    const found = [...this.sessions.get(sessionId) ?? []].filter(([, frame]) => frame === frameId);
    if (found.length > 1) throw observerUnavailable("observer_replaced");
    return found[0]?.[0];
  }
}

// Finds the field in this extension's own world. Everything here only reads, so a
// failure leaves the page as it was and is never an unsupported field.
export async function prepareEditText(frames, { frame, target }, command) {
  const missing = () => observerUnavailable("no_receiver");
  await frames.send(target, "Runtime.enable");
  const until = performance.now() + CONTEXT_WAIT_MS;
  let executionContextId = frames.contexts.find(target, frame.frame_id);
  while (executionContextId === undefined && performance.now() < until) {
    await new Promise(resolve => setTimeout(resolve, 10));
    executionContextId = frames.contexts.find(target, frame.frame_id);
  }
  if (executionContextId === undefined) throw missing();
  const { object } = await frames.send(target, "DOM.resolveNode", { backendNodeId: command.params.backendNodeId, executionContextId });
  if (typeof object?.objectId !== "string" || !object.objectId) throw new Refusal("type_focus_not_ready");
  await frames.resolve(command);
  const current = () => { if (frames.contexts.find(target, frame.frame_id) !== executionContextId) throw missing(); };
  current();
  return { objectId: object.objectId, current };
}

// Once Chrome has this command, the text may be in the field. So everything but
// one of the function's own answers means that it isn't known.
export async function runEditText(chrome, target, { objectId }, { text, replace }, request) {
  try {
    const { result, exceptionDetails } = await bounded(chrome.debugger.sendCommand(target, "Runtime.callFunctionOn", {
      objectId, functionDeclaration: checkedEdit.toString(), returnByValue: true,
      arguments: [{ value: text }, { value: replace }, { value: request }],
    }), "reply");
    return !exceptionDetails && RESULTS.includes(result?.value) ? result.value : "unconfirmed";
  } catch (error) {
    if (error instanceof Refusal) throw error;
    return "unconfirmed";
  }
}
