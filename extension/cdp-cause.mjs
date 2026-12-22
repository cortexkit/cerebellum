// Chrome's debugger answers can quote addresses or page text, so they never
// leave the extension as they are. This maps the answers Chrome is known to
// give to a fixed word. cerebellum turns each word into a sentence for the
// agent (tool_result/refusal_text.rs, which must know every word here).
import { Refusal } from "./errors.mjs";

const CAUSES = [
  ["tab_closed", /^no tab with (?:given )?id\b|\btab was closed\b/i],
  ["debugger_detached", /^debugger is not attached\b|^detached while handling command\b|\btarget closed\b|^session with given id not found\b/i],
  ["frame_gone", /^no frame (?:with|for) given id\b|^frame with the given (?:frame)?id\b|^frame (?:with id \d+ )?was (?:removed|detached)\b/i],
  ["element_gone", /^could not find (?:node|object) with given id\b|^no node (?:with given id )?found\b|^no node with given id\b|^node with given id does not\b|^node is detached\b|^cannot find node\b/i],
  ["element_hidden", /^could not compute (?:content quads|box model)\b|^node does not have a layout object\b|^node is either not visible\b/i],
  ["element_not_focusable", /^element is not focusable\b/i],
  ["page_loading", /^execution context was destroyed\b|^cannot find (?:default execution )?context\b|^inspected target navigated or closed\b|^not attached to an active page\b/i],
  ["time_limit", /\btimed out\b/i],
];
export const CDP_CAUSES = Object.freeze([...CAUSES.map(([cause]) => cause), "other"]);

export function cdpCause(error) {
  // Our own time limit is the only refusal here that says why Chrome failed.
  if (error instanceof Refusal) return error.reason.endsWith("_deadline") ? "time_limit" : "other";
  let message = error?.message;
  // Chrome sends most answers as a serialized error object, others as text.
  try { message = JSON.parse(message)?.message; } catch { /* Plain text. */ }
  if (typeof message !== "string") return "other";
  return CAUSES.find(([, pattern]) => pattern.test(message))?.[0] ?? "other";
}

export const cdpError = (error, cause = cdpCause(error)) => new Refusal("cdp_error", undefined, { cdp_cause: cause });
