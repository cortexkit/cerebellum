import { Refusal } from "./errors.mjs";

// chrome.debugger.sendCommand rejects with an Error whose message is Chrome's
// CDP error object serialized as JSON, for example
// {"code":-32000,"message":"DOM agent hasn't been enabled"}. Relay only that
// code and its fixed protocol message, so cerebellum can say which command
// failed and why. Chrome's optional `data` field is dropped, and any other
// rejection, or a message that is long or multi-line, keeps the generic text.
const MAX_CDP_ERROR_MESSAGE = 200;
// What Chrome says, outside the protocol, when the attachment itself is gone.
const DETACHED = [/^debugger is not attached to the tab with id: \d+\.?$/i, /^detached while handling command\.?$/i];

export function debuggerError(error) {
  try {
    const cdp = JSON.parse(error?.message);
    if (Number.isSafeInteger(cdp?.code) && typeof cdp.message === "string" && cdp.message.length <= MAX_CDP_ERROR_MESSAGE && !/[\u0000-\u001f\u007f]/.test(cdp.message)) {
      return { code: cdp.code, message: cdp.message };
    }
  } catch { /* Not a CDP error object. */ }
  const code = Number.isInteger(error?.code) ? error.code : -32000;
  if (DETACHED.some(known => known.test(error?.message))) return { code, message: "The debugger was detached from the tab" };
  return { code, message: "Chrome debugger command failed" };
}

// Remember which command Chrome rejected or left unanswered. The error passes
// through callers that no longer know it.
export function commandFailed(method, error) {
  if (error instanceof Error) error.commandMethod ??= method;
  return error;
}

// The refusal for a command the extension sent on its own, not for the plan.
export function commandRefusal(error) {
  if (error instanceof Refusal && error.reason === "cdp_error") return error;
  const method = error?.commandMethod;
  if (!method) return new Refusal("cdp_error");
  const problem = error instanceof Refusal ? { code: -32000, message: "Chrome didn't answer in time" } : debuggerError(error);
  return new Refusal("cdp_error", "read again", { command_error: { method, ...problem } });
}
