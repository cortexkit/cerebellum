# The Alfonso extension for Chrome (development copy)

An unpacked, plain-ES-module Manifest V3 extension for the **user** browser target,
where a Fonso, your AI partner in Alfonso, works in your own Chrome.
It keeps automation in its recorded blue **Fonso** tab groups, one for each window
where a tab was handed over, and attaches Chrome's
debugger only for each CDP plan (an ordered, bounded batch of Chrome DevTools
Protocol commands for one claimed tab). There is no bundler, package install, telemetry,
logging, page-text persistence or background debugger attachment.

## Load and hand over tabs

1. Install the signed native host and its Chrome NativeMessagingHosts manifest
   using cerebellum's native-host installation command when available (the installer
   is not included in this directory). Its name must be
   `com.cortexkit.cerebellum`, allowed origin
   `chrome-extension://ffbopfgglnaaeofdlccenjbaclhhfemi/`.
2. In normal Chrome 137+, open `chrome://extensions`, enable **Developer mode**,
   choose **Load unpacked**, and select this `extension/` directory. Branded Chrome
   ignores `--load-extension`; only the approved scratch-profile Chrome for Testing
   acceptance probe should use that switch.
3. Click the extension's toolbar button (pin it if needed), or use the page context
   menu's **Hand tab to a Fonso / take it back**. The named tab joins the blue Fonso
   group of its own window, which is made if there is none. Click again to take it back. Moving it out of the group also withdraws it
   immediately; stale handles/input refuse. Hand-over never activates another tab.

Only the recorded group ids are trusted; naming another group Fonso does not
make it eligible. Moving a whole recorded group to another window keeps its tabs
handed over. If that window already has a recorded group both stay, and the button
uses the one the person touched last. Moving a tab straight from one recorded group
to another keeps its handle and claim, but a tab dragged by hand between windows is
in no group on the way: it is withdrawn, and dropping it in another recorded group
is a new handover.

The record of the groups lives in `chrome.storage.session`, which Chrome
clears when the extension is reloaded or updated, and a copy in `chrome.storage.local`.
After a reload the extension re-adopts each of its groups only if the recorded id,
window, title (Fonso), colour (blue) and at least one recorded member tab still
match; the members come back as unclaimed handed tabs with new handles, also after
an update. A group that does not match is dropped from the record and left alone.
A browser start discards the record, because ids restart then; tabs must be handed over again.
The first public extension starts this record. Development revisions up to 38 kept one
group, titled "Agent", in a record of another form. That older record isn't read: it is
deleted, its group is left alone, and its tabs must be handed over again.
The extension does not list/read/drive outside tab contents.
It remembers only active tab/window **ids** for the popup exception below. Hand-over
never moves a tab to another window. Tabs a Fonso creates open with
`active:false` and are not eligible until grouped: in the opener's group if there is
an opener, else in the group of the tab the session used last, else in the group used
last. If a handover fails, the button shows "!" and its tooltip one plain sentence
(`handover-text.mjs`). Close/Goodbye never closes any
tab. Close takes handed tabs and tabs the Fonso opened out of their group; Goodbye
takes out only the opened ones, and handed tabs stay for the next Fonso. The extension
has no code that closes a tab. Chrome keeps a chip in the bookmarks bar for a group
whose tabs were closed while grouped, and an extension can't remove it.

The native port sustains the worker on supported Chrome. A lost port schedules
reconnect with a Chrome alarm; a restarted worker also connects anew. Old commands
are never replayed, handles rotate on worker restart, claims/baselines are cleared,
and a new authorized read is required before input. Every CDP plan detaches on
completion, error, withdrawal, Cancel or disconnect. DevTools/other debugger
ownership refuses rather than being taken over.

## Popup limitation (explicit owner-approved exception)

For a known new-tab link, cerebellum's user-browser adapter should issue `open_tab` with `url` and
`opener_tab`, not click the link: `tabs.create({active:false,openerTabId})` followed
by `tabs.group` keeps it background-only. `tabs.create` has no `groupId` property.

A script-created `window.open`/native popup **may briefly activate** before Chrome
notifies the extension. For a popup that a Fonso's input on a Fonso-group opener
caused, the extension puts that popup in the opener's group, which may move it to the
opener's window, gives it the opener's claim, restores the
remembered tab/window ids if they still exist, and marks the opener's CDP reply
`popup_activated_briefly:true`. A tab the person opens from a group member gets none
of this; if Chrome puts it in a Fonso group it is listed as an unclaimed handed tab.
This recovery is a narrow exception
to the otherwise strict no-focus-change rule, **not** a guarantee of zero transient
activation. Popups from openers outside the Fonso groups are never touched. Recovery cannot restore
a remembered tab/window that the person closed, and Chrome's event timing still
needs an operator-approved real-Chrome probe observing activation throughout both
explicit-open and script-popup fixtures. No after-the-fact repair is used for a
Fonso's ordinary actions.

## Adapter boundaries and current limits

Read [`PROTOCOL.md`](PROTOCOL.md) for exact wire/plan/result schemas, native host
name, epoch semantics, method allowlist, chunk limits, deadlines and cancellation.
The extension is a bounded CDP adapter, not a second snapshot renderer or permission
store. The cerebellum user-target adapter must enforce per-site permission and
recheck the landing site's permission after every navigation/redirect,
filter unauthorized frame contributions before returning content, classify live
input targets and enforce credential/payment floors. Raw CDP plans must never be
exposed as an unadmitted public tool.

The allowlist supports an explicit subset of the current driver's AX/DOM traversal,
geometry, navigation, screenshots and classified input. Runtime function calls are
fail-closed behind four SHA-256 pins for the browser adapter's exact text selection,
append-caret, focus-check and native-option declarations. Tests independently hash each declaration
and reject a one-byte change. Ordinary text goes in with the extension's own
`Extension.editText`, whose function no plan can supply. It intentionally refuses browser-wide
Target bootstrap/activation, downloads, Runtime.evaluate and arbitrary JavaScript.
OOPIF child sessions are discovered only beneath the claimed tab's per-action
attachment. Protocol v2 maps CDP frames to webNavigation by parent chain and URL,
with document ids when exposed. Ambiguous or stale child reads are omitted with
a marker and a partial-snapshot flag; the rest of the page remains readable.
Input through an unverified frame still refuses. Reads
include embedded frames under the top site's grant; child input needs that
frame's origin grant. Missing sentinel/frame coverage also refuses input. These limits must remain visible to the
adapter and real-Chrome acceptance probes; a test double does not establish actual
Chrome compatibility or frame/site authorization.

## Offline extension harness

Without a native connection, a fresh normal install opens `welcome.html`.
The demo requires both **Try the demo** on that page and the toolbar action
in the practice tab it opens. The list is a separate extension window. The
demo submits fixed plans to the same Agent used by native messaging, restricted
to the main document at `https://cortexkit.io/extension-demo`. A person's page
input stops the steps; the toolbar then returns the tab. A native connection
first waits for the demo's temporary custody to end. Demo handles and groups
are never saved in the extension's normal custody records.

The practice page lives in `extension-demo/index.html`, outside the extension
package. The hosted real-browser test uses a scratch, headless Chrome 149+
and serves that file on loopback under its production address. The same test
can save screenshots on a build runner with a headless Chrome binary:

```sh
python3 -B scripts/extension-demo-browser-test.py --chrome /path/to/chrome --pictures /path/to/pictures
```

### Node tests

Run from the repository root:

```sh
node --version
node extension/test-gate.mjs
```

The shared gate runs `node --test --test-reporter=tap` with its working directory
set to `extension/tests/`, propagates any test failure, and refuses a missing or
zero test count. It is a phase of
`scripts/rust-test-gate.sh` and an explicit step of the Linux CI job, using the
runner's existing Node. The harness uses only Node's built-ins and Chrome doubles: no network, real browser,
operator profile, consent dialogs or durable journal. It tests membership races,
route-bound handles, detached and mid-action human input, click/activation (not
cursor movement alone), worker loss,
per-plan detachment, Cancel/chunks/reconnect, SHA-256 Runtime function-pin rejection and both popup
paths. `node --check` on shipped JS modules supplies syntax checking; this plain-JS
slice has no TypeScript package/typecheck. The Rust repository gate is still required
alongside these extension tests. For Linux and Windows browser image checks,
see CI's **Real browser predicates** job (`real-browser`). It uses disposable
profiles and checks parent and peer identity, not extension loading or a
browser-initiated native-messaging session. `checked-edit.mjs` in that job loads
this extension with a stand-in service and checks `Extension.editText` in Chrome. The local Chrome for Testing probe
is separate and still requires operator approval and a scratch profile.
