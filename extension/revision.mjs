// The newest contract this extension speaks: the plans cerebellum sends and the
// replies and refusals this extension returns (see PROTOCOL.md, also for how to
// change it). With an older cerebellum it speaks that one's contract instead
// (see contract.mjs). Cerebellum names the revision each operation needs and
// refuses it from an older extension. Raise it by one, together
// with EXTENSION_REVISION in crates/cerebellum/src/user_browser/revision.rs,
// whenever a plan, reply or refusal shape changes, or when an extension fix
// must reach the person's Chrome. Revision 8 runs native option selection in
// an isolated world; revision 9 observes downloads triggered by clicks;
// revision 10 diagnoses observer failures and retries a dropped sample;
// revision 11 adds bounded page settlement and waits for a tab's first paint
// before mouse or key input, since an unpainted tab drops input Chrome acks.
// Revision 13 checks the fractional click point again immediately before input.
// Revision 14 guards navigation during input plans.
// Revision 14 verifies hidden-frame geometry before masking screenshot pixels.
// Revision 14 presents a claimed tab to the person.
// Revision 14 verifies connected public peers for all-public-sites grants.
// Revision 15 keeps checking paused document requests during cancel cleanup.
// Revision 15 samples hidden iframe bounds across screenshot capture.
// Revision 16 guards popup document requests with Chrome session rules.
// Revision 17 extends the popup guard and masks hidden frames in background tabs.
// Revision 18 normalizes popup rule host keys and masks entire captures when needed.
// Revision 19 keeps non-custody navigation blocks private and rechecks rule coverage before dispatch.
// Revision 20 identifies the guard before dispatch, verifies live group membership
// before input, guards cleanup releases, and withholds the blocked destination
// and its grant status after custody changes.
// Revision 21 waits for confirmed popup rules, checks the press hit after the
// membership query, and invalidates custody detail when live membership differs.
// Revision 22 retries a screenshot once when only its geometry watch expires.
// Revision 23 withholds blocked destinations when any rule inventory sees a
// custody break or Chrome reports an update to the Agent group. A membership
// hint also invalidates the last group check before guarded input can dispatch.
// Revision 24 also withholds blocked destinations after a settle poll sees
// a tab outside the Agent group.
// Revision 25 checks keyboard target focus from the frame's isolated world.
// Revision 26 binds that check and a focus readback to guarded keyboard input.
// Revision 27 can also confirm same-document focus traversal after Tab or Shift+Tab.
// Revision 28 bounds input times separately for each frame's clock.
// Revision 29 also uses message order to distinguish events on rounded clock ticks.
// Revision 30 requires an acknowledged, per-command input mark for attribution.
// Revision 31 requires a matching Chrome event stamp or a derived event of its anchor.
// Revision 32 omits typed line breaks on a verified single-line input.
// Revision 33 converts input stamps with the document's time origin and
// reports why an event missed its mark in probe diagnostics.
// Revision 34 converts input stamps with the live wall-to-monotonic offset,
// measured at a Date.now() millisecond edge when the mark arrives.
// Revision 35 mints short tab handles (`t-` and six base32 characters)
// instead of UUIDs.
// Revision 36 returns one claimed handed tab without closing it.
// Revision 37 lets a click's page load reach a site approved only for reading,
// while other request methods still need the click's approval there. It also
// names the approval a blocked navigation lacked, lets a tab leave Chrome's
// error page, and checks that a field or code editor is empty before typing
// with clear_first.
// Revision 38 counts pages and views the person opens during a click as the
// person's, never replaces a page just loaded over Chrome's error page, and no
// longer names an ad blocker's stop as the guard's. Older copies answer in the
// same shape without these fixes, so guarded plans require it.
// Revision 39 gives each window its own Agent group, so handing over a tab
// never needs or moves it to another window. The groups are titled "Fonso", and
// tabs an agent opened leave them when it closes or its session ends. The
// extension has an icon. status also names each tab's site, and refusals call
// this the Alfonso extension, as Chrome lists it. A tab that Chrome gives a new
// id, as when it discards one to save memory, keeps its handle and claim, and a
// read loads a discarded tab. The site is an optional field.
// It can also keep its debugger attached between the plans of one click or
// typing call, so a background page gets focus once and not again just before
// the input, and it names the command Chrome rejected while the navigation guard
// was set up. Older copies still click and type, one attachment per plan.
// Revision 40 has the key, and so the ID, that the Chrome Web Store gave the
// extension. Nothing else changes. A copy from before has another ID, so the
// native host refuses it.
// Revision 41 reads which contract cerebellum speaks and answers in that one, so
// a newer extension keeps working with an older cerebellum. For contract 41,
// status also carries the installed extension's own revision.
// Revision 42 gives Chrome 15 seconds instead of 2 to let go of a tab after an
// action, and to answer an attach that is still running then, before it ends the
// connection and every claim with it. Nothing cerebellum sends or gets changes.
// Revision 43 finishes a call although an embedded page that isn't approved was
// stopped, and names its site in the reply. A refused open_tab says whether the
// tab stayed open. A navigation can leave a page that another extension has a
// frame in, through about:blank. A tab that Chrome makes only after its open_tab
// was stopped leaves the Fonso group, and a restarted worker still knows which
// group a Fonso used last. The group record of revisions up to 38 isn't read.
// It no longer takes for the person's what a page answers to the agent's own
// click or key, also on a slow computer, confirms a key by where it arrived, and
// names in the refusal what counted.
// Revision 44 keeps the agent's own input recognizable when Windows slews its
// clock. The plans and answers are unchanged; older copies still work without
// this repair.
// Revision 45 guards verified mouse input at the control it was sent to.
// It also makes Chrome draw a page in a background tab before focus emulation, so
// the first click there doesn't wait seconds or get refused.
// Revision 46 enters ordinary text with one checked edit (Extension.editText)
// instead of a key event for each character. Older contracts keep the keys.
// Revision 47 adds an offline demo without changing the native plans or replies.
// The manifest `version` cannot serve here: Chrome keeps running whatever unpacked copy it loaded, and an old copy
// can carry the same `version` as a new one.
export const EXTENSION_REVISION = 47;
