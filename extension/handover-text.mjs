import { attachFailureKind } from "./attach-errors.mjs";

// PROVISIONAL WORDING: every sentence the person reads on the toolbar button
// when handing over a tab fails. They are plain sentences without a reason code.
const SENTENCES = {
  browser_page: "This page can't be handed over. Chrome keeps its own pages private.",
  extension_page: "This page can't be handed over. It belongs to another extension.",
  tab_gone: "This tab was closed before it could be handed over.",
  left_group: "This tab left the Agent group before it was handed over. Try again.",
  group_gone: "The Agent group closed before this tab joined it. Try again.",
  dragging: "Chrome can't hand over a tab while a tab is being dragged. Let go of it and try again.",
  no_groups: "This window can't have an Agent group. Move the tab to a normal Chrome window and try again.",
  handles_not_saved: "This tab couldn't be handed over. Reload the CortexKit extension on Chrome's extensions page and try again.",
  unknown: "This tab couldn't be handed over. Reload the page and try again.",
};

// Failures that are no defect: the page, the window or the person's own
// timing explains them. Any other failure belongs in Chrome's error list.
const EXPECTED = new Set(["browser_page", "extension_page", "tab_gone", "left_group", "group_gone", "dragging", "no_groups"]);

const REASONS = { tab_not_in_agent_group: "left_group", extension_error: "handles_not_saved" };

// Chrome has no error codes, so its fixed messages are compared instead.
const CHROME_MESSAGES = [
  [/^tabs cannot be edited right now/i, "dragging"],
  [/^grouping is not supported by tabs in this window/i, "no_groups"],
  [/^tabs can only be moved to and from normal windows/i, "no_groups"],
  [/^no group with id/i, "group_gone"],
];

function failureKind(error) {
  if (error?.reason) return Object.hasOwn(REASONS, error.reason) ? REASONS[error.reason] : "unknown";
  const message = String(error?.message ?? error ?? "");
  const known = CHROME_MESSAGES.find(([pattern]) => pattern.test(message));
  if (known) return known[1];
  const kind = attachFailureKind(error);
  if (kind === "restricted_page") return "browser_page";
  return Object.hasOwn(SENTENCES, kind) ? kind : "unknown";
}

// What to show and log for a failed handover. `cause` is for the console: a
// reason of ours or the kind of failure. Chrome's own message is left out,
// because it can quote the page's address.
export function handoverFailure(error) {
  const kind = failureKind(error);
  return {
    sentence: SENTENCES[kind],
    expected: EXPECTED.has(kind),
    cause: kind !== "unknown" ? kind : String(error?.reason ?? error?.name ?? "error"),
  };
}
