import { DEADLINES, Refusal } from "./errors.mjs";

const chromeMessage = error => String(error?.message ?? error ?? "unknown error").replace(/[\u0000-\u001f\u007f]/g, " ");

export function attachFailureKind(error) {
  const message = chromeMessage(error);
  if (/^another debugger is already attached to the tab with id:\s*\d+\.?$/i.test(message)) return "another_debugger";
  if (/^no tab with (?:given )?id[:\s]+\d+\.?$/i.test(message)) return "tab_gone";
  if (/^debugger is not attached to the tab with id:\s*\d+\.?$/i.test(message)) return "not_attached";
  if (/^cannot access a chrome:\/\/ URL\.?$/i.test(message)) return "browser_page";
  if (/^cannot access a chrome-extension:\/\/ URL of different extension\.?$/i.test(message)) return "extension_page";
  if (/^cannot access contents of url "chrome-error:\/\//i.test(message)) return "error_page";
  if (/^(?:the extensions gallery cannot be scripted|cannot access a Chrome Web Store page)\.?$/i.test(message)) return "restricted_page";
  return "unknown";
}

// The way out of a page with another extension's frame, added to the remedy for
// a service whose navigate can take it.
export const LEAVE_WITH_NAVIGATE = "or load the page again with navigate, which loses what's typed into it.";

export function attachRefusal(error, kind = attachFailureKind(error)) {
  const detail = { attach_failure: "rejection", attach_reason: kind };
  const remedies = {
    another_debugger: "DevTools or another extension is debugging this tab, so this call couldn't use it. Ask the person to close it, then take a snapshot.",
    active_plan: "Another call is still using this tab. Wait for that call to finish, then take a snapshot.",
    tab_gone: "This tab no longer exists. Call status to see which tabs you can use.",
    page_changing: "This tab was still changing pages. Wait a few seconds, then take a snapshot.",
    extension_frame: "Another extension has a frame open in this page, so this call couldn't use it. Wait a few seconds, then take a snapshot. If it happens again, ask the person to close that extension's panel on the page.",
    error_page: "This tab shows an error page, which can't be read or used. Open the site in a new tab with open_tab, or ask the person to reload this tab.",
    restricted_page: "Chrome doesn't let extensions use this page. Use a regular web page instead.",
  };
  if (error instanceof Refusal && error.reason === "attach_deadline") {
    return new Refusal("attach_deadline", `Chrome didn't connect to this tab within ${DEADLINES.attach / 1000} seconds. Take a snapshot to try once more. If that fails too, tell the person.`, { attach_failure: "deadline", attach_reason: "timeout" });
  }
  if (remedies[kind]) return new Refusal("debugger_busy", remedies[kind], detail);
  // Chrome's text can hold an address, so the remedy never quotes it.
  const message = Array.from(chromeMessage(error)).slice(0, 200).join("");
  return new Refusal("debugger_busy", "Chrome refused to connect to this tab, and its answer names no cause we know. Take a snapshot to try once more. If it is refused again, tell the person.", { ...detail, chrome_message: message });
}
