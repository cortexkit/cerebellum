# Extension bridge protocol v2

This is the inner command contract consumed by the user-browser adapter. The
extension does not render snapshots or decide site grants: cerebellum authorizes
the route, site, landing site, frames and classified target before creating a
plan, and renders its existing text/ref snapshots from the returned Chrome
DevTools Protocol (CDP) accessibility and DOM data. Grants for
other browser targets must not authorize these plans.

## Native connection and action lifecycle

Native host name: **`com.cortexkit.cerebellum`**. The extension id is
`ffbopfgglnaaeofdlccenjbaclhhfemi`, which the Chrome Web Store assigned. The store's
public key stands in `manifest.json`, so a copy loaded from a folder has the same id,
and `cerebellum-bridge-protocol` pins both. The native host, not the extension, constructs and
attests `host_hello`. Chrome's native messaging API performs stdio length framing;
the extension never writes length prefixes itself.

The host forwards the shared socket frame objects unchanged through native
messaging: `{type:"host_accepted", protocol:1, epoch:<positive safe integer>}`,
`{type:"host_refused", reason:<string>}`, and `{type:"relay", message:<message>}`.
The extension sends only `relay` frames. A fresh port needs `host_accepted` before
any invocation. Straight after it, cerebellum names its contract revision in a
relay message with id 0, before anything else:
`{id:0, epoch, body:{type:"contract", revision:<integer from 40>}}`. This is not a
member of `host_accepted`, because a native host of another version refuses that
frame if it has a member the host doesn't know, and then nobody connects. Every
native host passes relay messages on unread. "Versions that differ" below says
what the extension does with it. `tests/native-host-wire.json` holds a first `open_tab` exchange in
this exact shape; the extension's and the native host's tests both check it. Server-assigned ids/epochs must be JavaScript-safe integers
(1 through 9007199254740991); unsupported larger values are not rounded.

Messages are `{id, epoch, body}`. Invocation ids are positive; Goodbye, which is
about a whole route, and `contract` use `id:0`. The extension ignores an `id:0` body of
a type it doesn't know, and members of `contract` it doesn't know. Bodies follow `user_browser_bridge.rs`:

1. `attach`: `{type:"attach", route:{channel,epoch}, command:<plan>}`.
   Route channel is u16; route epoch is u32. The extension validates the **whole**
   plan, checks that the named tab is claimed by the route and belongs to the
   recorded Fonso groups, and attaches a debugger for CDP plans only. It
   does not run any CDP commands or input in this phase.
2. `attached`: `{type:"attached", extension_revision:<positive integer>}` as
   of revision 20, the lower of both sides' revisions. For a guarded plan or `release_tab`, cerebellum cancels and waits for cleanup
   instead of sending `dispatch` if the revision is absent or incompatible.
3. `dispatch`: `{type:"dispatch"}`. Exactly one dispatch is accepted.
4. `dispatched`: `{type:"dispatched", input_dispatched:false}` immediately
   acknowledges dispatch admission; it is not a promise that subsequent input
   will not happen. Terminal replies report whether a modifying step was sent.
5. One terminal result: `completed`, `refused`, `cancelled`, or chunked completion.
   Each terminal acknowledgement has `input_dispatched` and `detached:true`.
   A plan whose attachment is kept (see Focus holds) reports `detached:true`
   too: nothing of the plan still runs, and the extension ends the hold itself.

`cancel` stops attaching, further commands/input and chunk production; it never
undoes input. A dispatched mouse press or key-down has a release-only cleanup
exception while its debugger attachment is still held: refusal or cancellation
sends only the matching mouse release at the original point and button, or the
matching key-up without text, on the original debugger target. It never sends
another press or resumes the plan. The matching key-up is owed without a new
focus check, including on an interrupted path. The terminal reply still reports
`input_dispatched:true` when cleanup succeeds after input.
For guarded input, the extension queries the live Fonso groups before the final
renderer hit test and dispatch. A mismatch with the installed inventory refreshes
the session rules and repeats the input checks. A mismatch with recorded handovers
invalidates blocked-destination details even when the installed rules are current.
For a verified press, a Chrome event that signals a possible membership change
invalidates the live group check even if it arrives during the hit test. The
press gets at most two attempts to check the live group. If the second check is
invalidated or disagrees with the installed rules, the extension refuses with
`interaction_epoch_changed` before sending that press. Chrome does not make
the group check, hit test and command atomic: an unobserved membership change
can still race dispatch.
A matching release owed during cleanup refreshes a stale guard before sending.
If the refresh fails or its live check is invalidated, the extension tries to
apply the same rules without exempting already-open tabs outside the Fonso groups
and popup tree. It sends the release even if Chrome cannot confirm that update
and does not reuse that scope for more input.
The extension tries to mark an owed cleanup release with the observer. If the
observer is missing, unacknowledged, or the tab has left the group, the matching
release still goes to the original debugger target. Events without a valid mark
count as the person's; the stopped plan never resumes.
A late attach is detached, not replayed. If detachment cannot be
established in time (including an unresolved attach), the port is closed rather than
acknowledging a false `detached:true`. `goodbye` has `{type:"goodbye",route}` and
releases that route's claims without closing any tab. Connection loss clears
claims/baselines and stops old work before reconnect. New connections never
replay commands. Ignore stale epochs, ended invocation ids and duplicate dispatch.

Fixed deadlines: hello/attach/dispatch 5 seconds, whole reply 30 seconds, each
chunk 5 seconds. In a cleanup, Chrome gets 15 seconds to detach, and as long to
answer an attach that is still running; the other steps of a cancellation get
2 seconds. The bridge owns its FIFO queue;
overlapping extension invocations refuse as `action_busy` rather than forming a
second hidden queue. That includes an action that is still being cleaned up, so
the bridge sends nothing after a `cancel` until `cancelled` or another detached
terminal arrives. It answers its own caller after 2 seconds, and closes the
connection if the acknowledgement hasn't come after 20.

Attach rejections retain the `debugger_busy` machine code for compatibility;
their `remedy` distinguishes another debugger, a missing tab, a restricted page,
an error page and an unknown Chrome rejection. Chrome also rejects the attach if
any document in the tab is a browser page or belongs to another extension. If the
tab itself shows an HTTP(S) page by then, that is a passing state
(`page_changing`, `extension_frame`), and the remedy is to take a snapshot shortly. The remedy
of an unknown rejection never quotes Chrome, whose text can hold an address;
`chrome_message` keeps at most 200 characters of it inside the refusal JSON. The attach deadline remains `attach_deadline`,
and its remedy names the 5-second deadline rather than suggesting DevTools is
open. Refusal JSON also carries `attach_failure` (`rejection` or `deadline`) and
`attach_reason`; cerebellum forwards only the reason and remedy.
The next section says what contract 43 adds to `extension_frame`.
An existing pending attach refuses before contacting Chrome, with the separate
remedy to wait for debugger cleanup.

On Chrome's already-attached rejection, another attached active plan on the tab
is never disturbed. Otherwise the extension probes with `debugger.detach`,
which can detach only its own session. A successful probe permits one attach
retry; a rejected probe identifies another holder and permits no retry. The
probe and retry share the attach deadline, and cancellation prevents a late
probe from starting a new attach.

### Leaving a page with another extension's frame

Such a frame keeps the debugger out of the whole tab for as long as it is open,
so the page can neither be read nor left with `Page.navigate`. From contract 43 a
navigation can leave it through `about:blank`, which needs no debugger, loads
nothing and removes the frame. It also loses what is typed into the page.

- An `extension_frame` refusal of a plan without `interaction_epoch` carries
  `page_counters:{interaction_epoch, observer_continuity}`, which the observer
  gives without a debugger. They are absent if it doesn't answer within a second.
  The remedy names `navigate` as a way out.
- Cerebellum asks for the site as for any navigation. Then it sends the usual
  guarded `Page.navigate` with those counters and `leave_extension_frame:true`.
  The field is valid only in a plan with exactly that one command, a
  `navigation_guard`, both counters and no `focus_hold`.
- If the attach of such a plan fails with `extension_frame`, the extension still
  answers `attached`, without a debugger. Nothing happens to the page before
  `dispatch`. After it, the extension checks membership, claim and counters as
  for any navigation, sends the tab to `about:blank` once, waits at most 5
  seconds until that page is there, attaches, and runs the plan. If the attach
  succeeds at first, the field changes nothing.
- An address that only adds a `#` part to the open page's address is refused as
  `extension_frame`, because Chrome wouldn't load the page again for it.
- A refusal after the page was left and before `Page.navigate` was sent carries
  `page_left:true`.

A page whose `beforeunload` handler asks whether to leave keeps the tab until
the person answers, as with any navigation. The plan then refuses after the 5
seconds, without `page_left`.

## Closed plans

All plans have `version:2` (the native socket envelope remains protocol 1). Unknown plan/command fields refuse. Optional fields
are omitted, not null.

### Contract revision

Every `attached` acknowledgement and `completed` result (including a chunked one) carries
`extension_revision:<positive integer>` beside the fields below, and every
`refused` reason JSON carries it beside `reason` and `remedy`. The value is
`EXTENSION_REVISION` in `revision.mjs`, or cerebellum's revision if that is
lower; cerebellum checks it before decoding
anything else. Revision 8 runs native option selection and confirmation in an
isolated world so it reads the browser's selection, not page-supplied properties.
Native option selection requires revision 8; other operations still accept revision 4. A missing or
unsupported lower revision refuses as `extension_outdated`, with a remedy that
says how the person gets the new version. A higher one refuses as
`extension_newer`; only revision 40 and earlier, which know no other side's
revision, can still send that, or a broken extension. Guarded plans
require revision 38 at Attach, before Dispatch; `release_tab` requires revision
36, and `focus_hold` and `release_focus` require revision 39. The optional
`clickTarget.approvedBackendNodeId` field requires revision 45, and
`Extension.editText` requires revision 46, whatever else the plan has. Raise both
constants together whenever a plan, reply
or refusal shape in this document changes, or a fix must reach the person's
Chrome ("Changing the contract" below); a test compares them. `scripts/extension-revision-check.sh` fails when
the files Chrome runs change without a raise. The manifest
`version` is not this revision: Chrome keeps running whichever unpacked copy it
loaded, and that copy's `version` says nothing about the reply shapes it sends.
The result tables below omit `extension_revision`.

### Versions that differ

Google updates the extension days before or after the person updates cerebellum,
so either can be the newer one. **The extension speaks cerebellum's contract, not
its own.**

- **Which contract:** the revision in the `contract` message. Without that message
  it is 40, the first version in the Chrome Web Store, because services of
  contract 40 don't send it. The first message or the first `attach` settles it
  for the connection; each new connection starts at 40 again, since the person can
  go back to an older cerebellum. A `contract` message whose `revision` is not an
  integer of at least 40 closes the connection.
- **An extension newer than cerebellum** takes the plans and gives the replies of
  cerebellum's contract, and stamps that revision. It never stamps more than its
  own: cerebellum lets a revision do what that revision guards.
- **An extension older than cerebellum** stamps its own revision. Cerebellum names
  the revision each operation needs and refuses the operation from an older one.
- **A revision never switches a check off,** on either side. In cerebellum a
  revision that is too low gets the operation refused. (Below revision 39 a click
  makes the same checks with one attachment per plan, because holds don't exist.
  Below revision 45 a click uses the verified hit test without the press guard.)
  In the extension a check may depend on the contract only if the older contract
  has no field for it; then it uses the strictest reading of the plan it got.
- **The installed revision:** from contract 41, `status` also carries
  `installed_revision`, the extension's own. Cerebellum shows it to the agent
  as `extension_revision`, and bases no check on it.

### Changing the contract

For a new or changed plan, reply or refusal, or a behaviour cerebellum relies on:

1. In the extension, put the difference behind `contract.has(<new revision>)`
   (`ServiceContract` in `contract.mjs`; `Agent` and `NativeBridge` hold the
   connection's). That is the one place that knows what cerebellum speaks. A
   difference that both contracts can bear, such as a fix, needs no question.
2. Raise `EXTENSION_REVISION` by one in `revision.mjs` and `user_browser/revision.rs`,
   say there what it brings, and add the digest line that
   `scripts/extension-revision-check.sh` prints.
3. In cerebellum, use the new behaviour only after `require_revision` (or a minimum in
   `invoke` and the bridge's Attach check) has found the new revision.
4. The recorded contracts in `tests/contracts` must replay unchanged. Its README says
   how to add the new one.
5. Ship the extension first. When Google has approved it and Chrome has had time
   to update it, ship the cerebellum that uses it. A review takes days, so make a
   fix in cerebellum alone wherever that is possible.

| action | fields besides version/action | result |
| --- | --- | --- |
| `status` | none | `{tabs:[{tab, claimed, handed, interaction_epoch, site?:string or null}], connection_epoch, installed_revision?:integer}` |
| `open_tab` | optional `url` (HTTP(S), default `about:blank`), optional `opener_tab` (claimed handle from this route) | `{tab, interaction_epoch, connection_epoch}` |
| `claim_tab` | required `tab` (unclaimed handed handle, or already claimed by this route) | `{tab, interaction_epoch, connection_epoch}` |
| `release_tab` | required nonempty `tab` (handed handle claimed by this route) | `{tab, connection_epoch}` |
| `release_focus` | required `tab` | `{tab, connection_epoch}` |
| `close` | none | `{connection_epoch}` |
| `cdp` | required `tab`, required nonempty `commands` (maximum 256), optional `interaction_epoch` and `observer_continuity` (both required for input and observed navigation), optional `navigation_guard` (sent by the adapter on actuation plans), optional `focus_hold` (`begin`, `keep` or `end`), optional `leave_extension_frame` (`true`, see above) | `{tab, results:[...], interaction_epoch, interaction_cause?, observer_available, observer_continuity, connection_epoch, popup_activated_briefly?:true, navigation_settled?:boolean, error_page?:"blocked" or "not_loaded", embedded_blocked?:[origin,...], embedded_blocked_more?:integer}` |

`tab` is a short handle, never a Chrome tab id: `t-`, two characters naming the
extension load and six random characters, all lowercase base32 (`a`-`z`,
`2`-`7`), such as `t-bak3f9q2`. Handles are not secrets, but they never name
two tabs. The extension counts its loads in `storage.local`: a reload, update,
re-enable or browser start begins a new load, a service-worker restart does
not. Handles from different loads therefore differ until the count wraps after
1,024 loads. Within a load, the extension keeps every handle it minted, current
or retired, and each tab's current handle in `storage.session`, so a restarted
worker keeps every tab's handle and never mints a retired one; a draw that
repeats one is drawn again. A handle is handed out only after it is stored. If
the extension cannot store its load count or a new handle, it mints none and
refuses with `extension_error`; an agent-opened tab that Chrome won't ungroup on
close keeps its group and gets a new handle, or leaves custody if none can be
stored. Lookup is by exact match only.
Revision 34 and earlier minted UUIDs.

Chrome can give an open tab a new id. It does so when it discards a background
tab to save memory. The handle, the kind (handed or opened) and the claim then
move to the new id, once Chrome confirms that it is in a recorded group;
otherwise the tab is withdrawn. Everything about the old page ends: an action in
progress, its debugger attachment, and saved reads. A read of a discarded tab
first loads it in the background from the tab's history, as Chrome does when the
person opens the tab, so the page may be a cached copy. A form is never sent
again: if its answer isn't cached, the read reports Chrome's "Confirm Form
Resubmission" page as an error page. Chrome can also discard a page and keep the
tab's id (its `WebContentsDiscard` feature, off by default in Chrome 159). The
history can't load such a tab, so the read reloads it. Limit: if its page came
from a sent form, Chrome then brings the tab and its window to the front. A tab replaced while no worker ran is adopted
as an unclaimed handed tab with a new handle, because the stored record names
only its old id.

Status lists only this route's
claims and unclaimed handed tabs, not another route's claims or unclaimed
agent-opened tabs. From revision 39, `site` is the host of the tab's page as
Chrome spells it, with the port if it isn't the default one, such as `github.com`
or `localhost:3000`. It is null for a page without a host (blank, `file:`,
Chrome's own pages). It is left out if Chrome withholds the address, as for a
site the person closed to the extension. No other part of an address is sent.
Closing drops old handles and ungroups both the route's handed
tabs and its agent-opened tabs. Goodbye ungroups only the agent-opened ones; handed
tabs stay grouped, unclaimed and with their handles. No close path closes Chrome or
a tab.

The extension never closes a tab, so a tab that `open_tab` created stays open if
a later step fails, for example because Chrome doesn't group it. From contract
43 such a refusal carries `tab_left_open:true` if Chrome still has the tab. It
names no handle: the tab is not in custody, so no route can use it.
A tab that Chrome makes only after its `open_tab` was stopped is taken out of the
Fonso group again and stays open. `status` can't list it.

`release_tab` leaves the named tab open and returns only that route's claim on
that handed tab. The extension checks the exact handle and Fonso group membership
before checking route ownership, then checks whether the tab was handed over.
It uses no debugger and dispatches no page input. A rejected ungroup with the
original tab still in custody reports `tab_release_refused` without a remedy.
An unconfirmed result, including a fresh handover under the same Chrome tab id,
reports `tab_release_unconfirmed`: call `status` rather than repeating the release.

CDP replies pair `interaction_epoch`, the counter of observed interactions and
unattributed navigation, with `observer_available`, which is true only after all
live frames answered the observer sample. `interaction_cause`, present once the
counter has moved, is a short code for the last thing that moved it:
`input.<event>.<main|subframe>`, naming one of the sentinel's event types and
whether it happened in the main frame or a child frame, or `navigation.main`
for a main-frame navigation the agent did not start. The page a click opens
and that page's own client redirect are not counted, but one is if Chrome
reports a browser action (address bar, bookmark, back, reload), or if the page it
left had input or nothing watched it for a while. A changed address without a
new page counts only if Chrome reports the address bar or back and forward, not
for the page's own `pushState` or link to an anchor. The code never carries page
text, URLs or field values; cerebellum passes on only codes from this
vocabulary and names them in a `state_changed_by_person` refusal's `detail`.
From contract 43 the extension's own `interaction_epoch_changed` refusal carries
the same code as `interaction_cause`, which cerebellum passes on the same way. It
is missing when the refusal has another ground, such as a tab that changed its
group just before the input.
`observer_available:false` never means no interaction occurred; its numeric counter
cannot authorize input. `observer_continuity` fences snapshots across observer loss
and replacement independently of the human-input counter. Unknown observation
refuses as `observer_unavailable`, not as a person-change accusation. This reply
shape requires matching current extension and Cerebellum builds.
Modifying plans carry the saved snapshot's continuity, not a newer baseline from
an internal classification read; a repaired observer cannot silently rebase old refs.

Observer injection is immediate and document-id scoped after `onCommitted`.
Before injection, the extension confirms Chrome's HTTP/S host access for that
document. Agent site consent is a separate permission and cannot grant Chrome
extension access. An initial blank tab without a live HTTP parent is deferred;
an embedded blank document may inherit its live parent's host access. A host-permission
binding error may retry once after reconfirming access and the same document;
this shares a two-injection budget with a fresh read's missing-receiver repair.
Input checks never reinstall or rebase a snapshot. Only an
agent-created `about:blank` tab without an opener may make its explicit first navigation without
observation: HTTP host permissions alone do not guarantee injection there. Since revision 37 any
claimed tab showing Chrome's error page may also navigate without observation. Chrome never lets
an extension run in an error page, so an observer could not appear, and the page holds nothing of
the person's. Both sides verify each exception, and navigation success waits for confirmed observation on the landing
document. A handed or already-loaded HTTP tab has no such exception, but for the blank page
that this extension has itself just put into the tab for the same claim (see "Leaving a page
with another extension's frame"). That one allows a guarded `Page.navigate` and nothing else,
and only while the tab still shows that same document. It ends when the person selects the tab,
anyone navigates it, the claim ends or changes hands, the tab leaves its group, or the
extension's worker restarts.

The extension recognizes an error page by the frame's `unreachableUrl` in
`Page.getFrameTree`. A reply that read the frame tree then carries
`error_page`: `blocked` if the guard stopped the page's request, otherwise
`not_loaded` (also after a worker restart, which forgets the cause). Chrome reports
a block without naming the extension that caused it. Unless the guard recorded the
block itself, it counts as the guard's only while the guard's rules are installed
for this tab, or for a tab that opened it as a popup, and only if they don't
allow the site. A child frame showing an error page is left out of the
observer sample, so it does not make the rest of the tab unreadable. A child
whose navigation was only cancelled keeps its document and is still sampled.

Each command is `{method:<string>, params:<object>}` with an optional complete
scope `{frame_id:<CDP string id>, loader_id:<CDP loader id>, session_id:<owner>}`.
The owner is `root` (the claimed tab) or a stable child target id, **not** an ephemeral debugger
session id. Scoped input is accepted only after the extension rediscovers the
frame and verifies all three fields. `frame_stale` refuses missing or navigated
frames; `frame_ambiguous` refuses more than one matching candidate. Read-only
commands for the top document do not require a webNavigation association.

An unscoped `Page.getFrameTree` returns a composite tree including OOPIF trees.
Its `cdp` reply also includes `frame_mappings:[{frame_id, parent_id?, loader_id,
session_id, url, web_navigation_frame_id?, document_id?, unreadable_reason?, remote_ip_address?}]`.
Revision 12 adds `remote_ip_address`, a literal server IP, when an unambiguous
HTTP(S) document request was observed while the tab belonged to a Fonso group.
The extension binds the address at commit to the Chrome document id, discards
it on tab withdrawal, and does not persist it. Missing addresses (including
older extensions, cache hits, and responses without a peer) mean unknown.
The tree result also reports `frame_coverage_complete` when all live
webNavigation documents matched the CDP tree, so a screenshot can distinguish
an entirely verified tree from one that might contain an unverified frame.
`unreadable_reason` is `ambiguous` or `stale`; such an entry has no verified
webNavigation identity and does not authorize input. The extension joins
`webNavigation.getAllFrames` to CDP by the parent chain and exact URL, narrowing
by `documentId` when exposed by both APIs. It verifies webNavigation document ids
before and after discovery and compares the CDP tree across the read. A changing
tree is retried once; if it changes again, only affected child subtrees are
omitted. URL duplicates without a document-id proof are marked ambiguous, never
resolved to an arbitrary sibling. Stray navigation entries and sessions without
a reachable parent in the claimed tab's tree do not invalidate readable documents. Cerebellum
renders `[embedded frame not readable: ambiguous|stale]` at the iframe owner,
removes its refs, and reports `truncated:true`. The top document stays readable
even if its webNavigation mapping is unavailable. Input and scoped child commands
still refuse omissions exactly as above; each revalidates before and after
dispatch. WebNavigation numeric ids never address CDP commands.

After the bridge receives `dispatch` for a validated and attached CDP plan,
the extension internally sends exactly
`Target.setAutoAttach` with `{autoAttach:true,waitForDebuggerOnStart:false,
flatten:true,filter:[{type:"iframe",exclude:false},{exclude:true}]}` to the claimed
tab and recursively to its attached iframe sessions (Chrome 125+, below the
manifest's minimum version). Child `Page.getFrameTree` roots establish which
stable target owns each frame, without assuming target ids equal frame ids.
Chrome can omit OOPIFs entirely from the parent's tree; child roots are grafted
using their explicit CDP `parentId`, only beneath an already reachable parent.
An iframe owner in the parent AX tree whose child was not included (including
undiscovered, failed, empty or bounded captures) is also marked unreadable and
cannot retain an actionable ref, even if discovery returned no child entry.
Only descendants of this attachment are addressable; caller-supplied raw sessions
or target attach commands are not admitted. Detaching the tab after a plan
detaches its children too; nothing is retained across actions except ref identity.

### Focus holds

Focus emulation ends with the debugger attachment. If every plan had its own, a
background page would lose focus and become hidden after each plan, and get both
back with the next one, the last time just before the input. Pages that load
their data again on `focus` or `visibilitychange` then replace the element that
was just checked. From revision 39 the plans of one click or typing call can
share an attachment, so the page gets focus once:

- `focus_hold:"begin"` attaches as usual. The adapter sends it with the plan that
  only enables focus emulation. The settle wait after it counts every request
  the page starts, instead of tolerating one that stays open.
- `focus_hold:"keep"` runs on the kept attachment and keeps it further.
- `focus_hold:"end"` runs on it too and detaches afterwards. The adapter sends it
  with the call's last plan, the one with the press and release.

A plan's `Fetch` guard, network watch, popup attribution and input marks end with
that plan, as they do without a hold. Only the attachment, its child sessions and
focus emulation stay. Every check still runs for each plan. A `keep` or `end`
plan without a matching hold refuses as `fresh_read_required` before any command;
it never attaches again, because that would change the page's focus after it was
checked. The adapter may then start over with `begin`, once.

A CDP error entry in the results does not end the hold, because the adapter looks
for a replaced element in the same view of the page. A refused or cancelled plan
does. So do a plan on that tab without `focus_hold`, `release_focus`, returning
or withdrawing the tab, closing it, `close`, Goodbye, connection loss, and Chrome
reporting the debugger detached. Another tab's plans do not, because agents can
work side by side. `release_focus` is how the adapter ends a call that stopped
between two plans; without it a hold ends after two seconds without a plan, and
at the latest twenty seconds after the first one. No hold spans an approval card:
the adapter has every approval before it sends `begin`.

Frame-aware `DOM.getNodeForLocation` returns an additional `frame_point:{x,y}`
in the resolved frame session's input coordinates. From revision 13, it uses
fractional viewport coordinates and a fixed isolated-world `elementFromPoint`
instead of Chrome's integer CDP hit test. The extension verifies the point from
the root renderer so an overlay cannot be bypassed, following iframe owners
through affine mappings. Perspective or unavailable geometry refuses. In a scoped
mouse press, `clickTarget` carries the verified backend node id and, for a passive
row hit, the ancestor backend ids up to the row. The extension strips `clickTarget`
before calling CDP. It checks row ancestry and direct listeners below the row,
and the exact recipient using fixed debugger and isolated-world operations.
No caller text is evaluated. The last comparison and press are separate Chrome
commands; a renderer mutation between them can still change the recipient.

Starting with revision 45, `clickTarget.approvedBackendNodeId` binds the press
to the approved control as well as the verified hit. When they differ, the
verified hit is the alternate recipient. The press must be followed by its
matching release in the same frame and plan. The extension arms a fixed
isolated-world function at the last hit's frame-local point, then reads it after
the release. It compares the nearest control in the actual event path with the
nearest control at the verified hit, so a newly inserted button cannot receive
input intended for its container. A stopped press refuses as `target_moved` with
`input_dispatched:false`. If the guard saw no event, the release result includes
`press_guard:"unseen"`; the service reports an unknown outcome and does not retry.
If the page is gone, there is no readback and the normal navigation checks apply.

Results are exactly `{result:<CDP result>}` or
`{error:{code:<int>, message:<string>}}`, in command order. Stop the plan at the
first CDP error; later commands are absent. The error is Chrome's own CDP code
and fixed protocol message (for example `-32000`, "DOM agent hasn't been
enabled"), which name the failure and carry no page content. Chrome's `data`
field is dropped. A message over 200 characters or containing control
characters, and any rejection that is not a CDP error object, becomes "Chrome
debugger command failed"; one that says the debugger is gone becomes "The debugger
was detached from the tab". Cerebellum reports the failing method, code and
message as the `detail` of its `cdp_error` refusal. It repeats only messages from
its own list of known ones; for any other it gives the method and the code. If a
command that the extension sent on its own fails while it sets up the navigation guard, the `cdp_error` refusal carries
`command_error:{method,code,message}`. Group/claim,
stale interaction, method allowlist and debugger-busy failures are **plan-level
refusals**, never a successful result containing an error entry.

### Result references within one attachment

To use a node/object resolved by an earlier command of the same plan, a parameter value may be
`{"$result":<earlier zero-based command index>,"path":[<string or integer>,...]}`.
It is substituted from that entry's `result` before dispatch. It cannot refer
forward, traverse a prototype, or include other fields. For example:

```json
{"version":2,"action":"cdp","tab":"opaque-handle","commands":[
  {"method":"DOM.getFlattenedDocument","params":{"depth":1}},
  {"method":"DOM.resolveNode","params":{
    "backendNodeId":{"$result":0,"path":["nodes",0,"backendNodeId"]}}}
]}
```

Result references do not authorize input or arbitrary JavaScript.

### Vetted CDP methods

Terminal dispatch accounting uses `terminal-read-only-methods.json`, shared with
the Rust bridge. A method absent from that array is mutating by default.
`Accessibility.enable`, `DOM.enable`, and `Runtime.enable` configure only the
per-action debugger; frame-owner, outer-HTML, quad and hit-test queries observe
the page without changing it. They are explicitly read-only so a child capture
does not mark the call dispatched. `Extension.hasFocus` is also read-only.
Input, focus emulation and selection/caret changes remain mutating.

Choosing a child session does not create a new action or work allowance. Its
plans use the same Rust dispatch gate and remaining action deadline as the root
session. Internal child attachment and geometry steps stay within their admitted
plan; they are not new caller commands and do not extend that deadline.

`commands.mjs` allows **exactly**:

- `Page.getNavigationHistory`, `Page.getFrameTree`, `Page.navigate`, `Page.captureScreenshot`, `Page.getLayoutMetrics`
- `Accessibility.enable`, `Accessibility.getFullAXTree`
- `DOM.enable`, `DOM.getFlattenedDocument`, `DOM.getOuterHTML`, `DOM.getContentQuads`,
  `DOM.getNodeForLocation`, `DOM.focus`, `DOM.resolveNode`, `DOM.getFrameOwner`,
  `DOM.scrollIntoViewIfNeeded` (modifying, requires the last read's interaction epoch)
- `Runtime.enable`, `Runtime.callFunctionOn` (hash-pinned only, below)
- `Input.dispatchMouseEvent`, `Input.dispatchKeyEvent`, `Input.insertText`
- `Emulation.setFocusEmulationEnabled` (only `{enabled:true}`)
- `Extension.wait` (local pseudo-command, described below)
- `Extension.settle` (local read-only pseudo-command; extension contract revision 11)
- `Extension.frameRects` (local read-only screenshot geometry check)
- `Extension.hasFocus` (frame-scoped keyboard focus check, contract revision 25)
- `Extension.prepareTypeClear` (guarded scoped native selection or select-all shortcut choice, requires contract revision 37)
- `Extension.typeClearState` (frame-scoped empty-field check, requires contract revision 37)
- `Extension.editText` (guarded checked edit of one field, described below, requires contract revision 46)
- `Extension.chooseNativeOption` (frame-scoped input, described below)

`Extension.chooseNativeOption` requires a verified frame scope. Under negotiated
contracts 43 and 44, it takes exactly `params:{backendNodeId:<positive integer>,
selectBackendNodeId:<positive integer>}` and resolves both nodes in the same
isolated world. It checks that the person's interaction with the tab has not
changed since the input baseline, then runs `CHOOSE_OPTION`, which verifies that
the option still belongs to that select before writing and returns the CDP
function result. Older contracts take only `backendNodeId` and use the option's
current select. The caller cannot supply a world, object ID or function.

Contract 45 adds a required string `optionLabel` to those two backend node IDs.
The label comes from the last DOM read. `LABELLED_CHOOSE_OPTION` compares that
string (including numbers) with the option's current label in the isolated
world just before selection. HTML whitespace is collapsed. For example,
`params:{backendNodeId:31,selectBackendNodeId:30,optionLabel:"Size 42"}` refuses a
label that now says `Size 43`. The CDP result has
`value:{optionLabelChanged:true,optionLabel:"Size 43"}`; the new label is capped
for display, neither selection nor events occur, and that step does not count
as dispatched input. Contracts before 45 keep their prior parameters and
result shapes.

`Extension.hasFocus` requires the same verified frame scope and backend node
parameter. It checks the input baseline and frame identity before sampling, then
rechecks them before returning. It resolves the node in an isolated world in
that frame and returns `{result:{value:<boolean>}}` without sending any input.
Only a focused document whose active element in the node's root is that exact
node can confirm focus. The caller cannot supply a world, object ID or function.

Guarded plans require `extension_revision:38` on `attached`. Older or missing
revisions are refused as `extension_outdated` and newer revisions as
`extension_newer`, in both cases before `Dispatch` with `input_dispatched:false`.
A guarded `char`, `Input.insertText`, or key-down includes the intended node as
`params.focusBackendNodeId` in its verified frame scope. A key-down
must be followed by its matching key-up in that scope. The extension strips the
focus parameter before calling Chrome. After the other asynchronous input
checks, including acknowledgement of the mark, it takes a fresh isolated-world
focus sample in the same plan. A false
sample refuses with `type_focus_not_ready` before sending text or either key
event, including the End pair used to set a number or email field's caret.
A preparatory `Extension.hasFocus` sample cannot substitute for this check.
`Extension.typeClearState` takes the same frame and backend node binding. In
an isolated world it returns a field kind, an emptiness boolean and the
renderer's select-all modifier, not any of the field text. `Extension.prepareTypeClear`
takes the same binding and selects only the contents of an ordinary field. A
`KeyA` pair that references its `result.value.modifiers` is skipped if the
ordinary field was already selected. Otherwise the editor receives its
platform's select-all shortcut before Backspace. A hidden or tiny field
outside a recognized editor refuses before any clear keys are sent. Guarded
typing can attach `clearKind` to its first editing key to recheck focus and
the field kind. If a visible native control has refilled since Backspace,
the extension reselects its value in that same check; editor surfaces must
still be empty. `clearKind` is never sent to CDP.

There is no await between evaluating the returned focus sample (with final
synchronous guard checks) and submitting the insertion or key-down. Focus can
still change in the last renderer-to-service-worker round trip or while Chrome
executes the command. That guarantee ends at insertion or key-down: the
matching key-up does not sample focus again before dispatch and may reach a
different recipient, including when sent as cleanup on the original debugger
target.

After the insertion or completed key pair, the extension reads focus again
before reporting success. Insertion still requires the original node to be focused.
A page may answer a key by moving the focus, for example into a list that the key
opened, so a key-down can also be confirmed by where it arrived: the last focus check
before it also notes, in the isolated world of these checks, the target of the next
trusted `keydown`. If that is the intended node, the key is confirmed wherever the
focus is afterwards. Only the matching `press_key` Tab and Shift+Tab
pairs can also confirm another connected, local element from a fresh isolated
sample in the same still-authorized frame and document, while that document
still has focus. Focus on the original node still counts when the page consumes
Tab. A negative same-node result by itself does not show traversal. Loss of
focus, an unreadable or ambiguous candidate, a detached node, a document/body
fallback or a frame owner that could lead into another document cannot confirm
traversal, even if the key arrived at the original node. An unconfirmed focus readback refuses with `type_focus_not_ready`
and `input_dispatched:true`; Rust reports `outcome_unknown`: the input was sent
but may have gone elsewhere. For a key, that means its `keydown` arrived at another
element. Readback does not establish where a key-up or an insertion went, or detect
a focus change that reverses before sampling. Focus inside an
opaque shadow root may still look unchanged if it is reported on the original
host; a different opaque host does not confirm traversal.

`Extension.wait` has exactly `params:{ms:<integer>}`, with `ms` from 0 through
2,000 inclusive. Other values or extra parameters refuse as `invalid_command`
before attachment; execution also clamps the timer to at most 2,000 ms. It is
classified as `wait`, not input or a read, returns `{result:{}}`, and sends no
command to the page. Cancellation, detach, or a connection change wakes it
immediately; the runner checks liveness and claimed-tab eligibility before
continuing. It remains absent from `terminal-read-only-methods.json`: time spent
attached can allow the page to change, so terminal accounting remains mutating.

`Extension.settle` takes `params:{ms,quiet_ms}` in milliseconds and returns a
`settled` boolean. It sends `Network.enable` only on the claimed tab's debugger
and observes its load status and requests until quiet or the deadline. It does
not send input or establish a new interaction baseline.

For input and navigation plans, the adapter sends `navigation_guard` with
two levels, `load` and `action`, a `settle:{ms,quiet_ms}` bound,
`fail_closed_on_cancel:true` and `guard_popups:true` so an older extension
cannot dispatch a plan with weaker protection, and optionally
`public_sites:{rules,excluded_suffixes}`. The latter supplies the adapter's
pinned public suffix rules and excluded DNS suffixes for an AllSites grant.
Each level is `{origins,domains,public_sites?:true}`; `public_sites:true` applies
the plan's one shared list to that level.

The request method picks the level. `GET` and `HEAD` need only `load`: the
destinations a `navigate` could open on its own. Every other method, and a
missing or unknown one, needs `action`: the destinations approved for the
action's own severity and hazards, since such a request can carry out the action
there. Each redirect hop is a new request judged by the method Chrome reports for
it, so a 307 or 308 keeps the stricter level while a 302 or 303 that turns a POST
into a GET uses `load`. The session rules for popups make the same split with
request method conditions.

The extension enables request-stage CDP `Fetch` for `Document` on that tab
and its iframe targets before dispatch. Each redirect hop is checked
independently. On cancellation the guard fails paused requests it has not
already approved until the debugger detaches, without waiting for settle.
Revision 17 also installs Chrome session rules for popup and frame document
requests. They exclude existing tabs outside the Fonso groups and the handed
tab's opener-descendant chain, and match initiator hosts
from the tab's frame inventory, granted hosts and continued document requests.
The rules allow exact origins, HTTPS domain grants and sites covered by the
pinned public suffix rules when a public-sites grant applies. Chrome's regex
size limit forces a conservative bound on DNS label length for public-sites
rules. Revision 18 removes the DNS root dot from domain match keys, not exact
grants. The five-second input activation window does not require the debugger
to stay attached. Membership checks and reuse wait for a pending rule write.
Reuse requires the same policy and tab and frame inventory, including Fonso group
membership, as the rules Chrome confirmed. Otherwise the plan waits for Chrome
to confirm removal, or refuses with `navigation_guard_busy` at its deadline.
The extension refuses if a required web initiator cannot be represented as a
Chrome rule key. If a group change is observed after inventory, the extension
refreshes the rules and rechecks input before dispatch.
A Chrome rule block need not report the blocked URL to the extension. When
Chrome identifies a new navigation target from the guarded tab or a related
popup, its blocked-client errors can also inform the current plan. Errors in
teardown or between plans can go unreported while the rules are still active.
Chrome does not identify which rule or extension generated such an error. A
successful guarded reply reports `navigation_settled`; a reported block refuses
with `navigation_blocked`. The following refusals take precedence over a block
found during navigation finish or cleanup:

- If a `chrome.tabs.get` status read actually rejects during explicit or guarded
  settle, the settle failure remains `tab_not_in_agent_group`; the rejected read
  withdraws custody if it is still recorded, and the refusal does not include
  a blocked destination or grant status. A new settle error during cleanup does
  not replace a refusal the plan already reached.
- If the plan has already refused with `type_focus_not_ready`, whether before
  dispatch or on unconfirmed readback, navigation cleanup does not replace that
  refusal. The reply still reflects whether input was dispatched.

A block raised before a settle poll or focus refusal still stops the plan.
When a block is reported, only if the route holds the tab's claim and the tab
is still handed over in a Fonso group does the refusal include its HTTP(S)
`origin` (never its path) or use `granted_navigation_blocked` for a covered
destination Chrome blocked. A named `navigation_blocked` refusal also carries
`approval`, the level the destination lacked: `load` or `action`. Chrome's
navigation error has no method, so a rule block at a destination approved only
for `load` reports `action`, and one at an unapproved destination reports `load`.

From contract 43, a block doesn't end the plan if it stopped an embedded frame's
request that only loads a page (`GET` or `HEAD`). The request stays blocked. The
plan goes on, and its `completed` result names the sites in `embedded_blocked`:
HTTP(S) origins, each once, at most eight. `embedded_blocked_more` counts the
rest, if there are more. The condition for naming them is the one above; without
it, both members are absent. An approved site that Chrome or another extension
blocked is not named, because another approval wouldn't load it. Everything else
stays a refusal: a block in the main frame of the tab or of a popup, and an
embedded request with any other method, because it may have carried the action.

The extension must be certain of both the frame and the method:

- For a request paused by `Fetch`, a child session means an embedded frame. In
  the tab's own session, its frame id must differ from the main frame's.
- Chrome's navigation error names the frame, but not the method. It counts as a
  page load if `webRequest.onErrorOccurred` reported a `GET` or `HEAD` for the
  same tab, frame and address at most a second before. Chrome reports that first,
  also for a request that the guard stopped at `Fetch`. After a redirect, Chrome
  156 gives only the origin of the address in the navigation error, so the origin
  alone matches too. A plan that is done waits up to half a second for the
  navigation error of an embedded request that has just failed.

Without that certainty the block is a refusal, as it is for every contract
before 43.

Chrome shows its error page in the stopped frame. No observer can run there, so
the frame no longer takes part in the observation of the tab, and the plan's
`observer_continuity` stays valid. That holds only for the document named in the
navigation error of a block recognized as above. Any other frame without an
observer, and any new page in this one, still makes the tab's state uncertain.

`Extension.frameRects` takes `params:{frames,hidden}`. `frames` lists the
expected `[frameId, loaderId]` pairs and `hidden` names the first unapproved
iframe in each hidden branch. The adapter verifies its live frame inventory and
layout owners. Under revision 18, `rects` contains one entry per named frame:
four CSS edges `[left,top,right,bottom]` in the top viewport, or the literal
string `"full_capture"`.
Only the documents that contain those owners and their ancestors are checked
for motion. The before/after geometry reads need no animation-frame callbacks.
Possible motion widens the mask to the containing frame or to the whole
capture. The two frame maps must agree. Cerebellum paints both sets of
rectangles on the PNG, unless either sample requests `"full_capture"`, which
blacks out the entire PNG in bitmap coordinates. The adapter does not hide or alter page elements, and a
geometry sample is not atomic with the composited image.

User-browser scroll plans enable focus emulation immediately before
`DOM.scrollIntoViewIfNeeded`, then wait 2,000 ms before reading layout metrics.
The ref form also reads its before-position at the start of the same plan.
Focus emulation lets a background tab draw and load feed content without
activating the tab or window. The debugger stays attached through the wait;
detachment ends focus emulation and restores normal background visibility.

`dom_full` snapshots use `DOM.getOuterHTML` with `backendNodeId` for both the
document and its outermost content/chrome landmarks. Cerebellum uses the shared
main-first layout when the markup exceeds `max_bytes` and retains the refs named
in its cut/omission comments. A `dom_full` zoom reads that ref's outerHTML in the
same verified frame session, under the same layout and byte limit; `ax` still
refuses zoom. SVG drawing contents are omitted before layout; the SVG element,
its attributes and a text title are retained.

A planned mouse release can internally enable `Page.downloadWillBegin` on its
debugger session. A matching session, frame and URL
tie the download to a navigation started by that click without a new document
commit. That navigation does not increment the person-interaction epoch; an
unmatched navigation still does. A matching debugger event can also arrive
without a navigation notification. In revision 13 the internal `download.url`
is used only to check it against the authorized destination or the clicked
document's origin. Neither the URL nor the server-chosen basename is reported
to the agent. The adapter may wait briefly for an attachment response, but a
popup reported after Chrome acknowledges release does not inherit the click's route.

A plan containing only `Emulation.setFocusEmulationEnabled(true)` prepares
the addressed document for physical input. The adapter waits at most a
second for Chrome's buffered first-paint timing in an isolated world. This
is not a caller evaluation command and consumes no mouse or key input. After
cerebellum rechecks the target and position, the actual input plan checks the
paint entry without waiting for another frame. An unpainted document refuses
without sending the press or key; focus emulation alone is not reported as
dispatched input. A paint entry does not prove a later event was delivered.
Cerebellum checks the connected extension's revision before sending focus or
input: revision 11 or later for paint-aware keyboard input, and revision 13 or
later for bound pointer clicks. A changed connection cannot reuse that check.

Everything else in caller plans refuses before attaching, including `Runtime.evaluate`, all
`Browser.*`/`Target.*`, `Page.bringToFront`, downloads, arbitrary JavaScript and
commands reaching another tab. The internal `Target.setAutoAttach` pin above is
not a caller command. CDP node resolution is **DOM.resolveNode**, not
Runtime.resolveNode. This adapter admits fewer accessibility tree, DOM, geometry,
navigation, screenshot and typing commands than the managed-browser driver,
which connects to Chrome over a debugging pipe. Its Target bootstrap and presentation
commands are not reusable here. The driver also uses a fixed devicePixelRatio
Runtime.evaluate and isolated-world geometry helpers; those are **not admitted**
by this contract and cannot be sent unchanged.

### Pinned Runtime function list

`Runtime.callFunctionOn` requires a nonempty string `objectId` (or a result reference
resolving to one), a string `functionDeclaration`, and `returnByValue:true`, with
no other parameters. SHA-256 is computed over the exact UTF-8 declaration, without
whitespace normalization. The digest must occur in `RUNTIME_FUNCTION_SHA256` in
`runtime-functions.mjs` and in the JSON list below. A test compares the
executable and documented lists, hashes the declarations independently, and
refuses a one-byte change. The extension's internal `HAS_FOCUS` and `CHOOSE_OPTION`
functions are not admitted in caller `Runtime.callFunctionOn` plans. The browser
adapter uses the matching declarations in `crates/cerebellum/src/user_browser/functions.rs`
and `crates/cerebellum-browser/src/browser/functions.rs`. All admitted function calls are
treated as modifying steps and require a fresh input baseline.

| Function | SHA-256 |
| --- | --- |
| SELECT | `5642611a1b2f6289d347bf6b0182feca100bb1cd024a91730bf48236a9924689` |
| APPEND_CARET | `ac62bcd9e6db95e84a42a90a37f286117b8ce6d3b0760ae1d1083c084d96bba7` |
| HAS_FOCUS | `2cd006d8e531e4e1c03b2e4bfebec513fe642134af0ddc6d7fb602ca9c835ffe` |
| CHOOSE_OPTION | `3279e7cf210068d4788752c43e025784258a6347a98fa59697e5ec4d6957be0f` |
| LABELLED_CHOOSE_OPTION | `f6f2cf6bc6491595472d1fedbeb0ddff9773aa3eac50bbd671d59d6f418341de` |

<!-- runtime-function-sha256 -->
```json
[
  "5642611a1b2f6289d347bf6b0182feca100bb1cd024a91730bf48236a9924689",
  "ac62bcd9e6db95e84a42a90a37f286117b8ce6d3b0760ae1d1083c084d96bba7"
]
```
<!-- /runtime-function-sha256 -->

Exact function declarations (also independently hash-tested in
`tests/functions-fixture.mjs`):

```js
const SELECT = "function() { if (typeof this.select === 'function') { this.select(); } else { const range = this.ownerDocument.createRange(); range.selectNodeContents(this); const selection = this.ownerDocument.getSelection(); selection.removeAllRanges(); selection.addRange(range); } }";
const APPEND_CARET = "function() { if (typeof this.setSelectionRange === 'function') { const end = this.value.length; this.setSelectionRange(end, end); } else { const range = this.ownerDocument.createRange(); range.selectNodeContents(this); range.collapse(false); const selection = this.ownerDocument.getSelection(); selection.removeAllRanges(); selection.addRange(range); } return true; }";
const HAS_FOCUS = "function() { return this.ownerDocument.hasFocus() && this.getRootNode().activeElement === this; }";
const CHOOSE_OPTION = "function(select) { if (!(this instanceof HTMLOptionElement)) { throw new Error('target is not an option'); } if (!(select instanceof HTMLSelectElement) || !select.isConnected || this.closest('select') !== select || !Array.prototype.includes.call(select.options, this)) { throw new Error('option is not in the approved select'); } const group = this.closest('optgroup'); if (this.disabled || select.disabled || (group && group.disabled)) { throw new Error('option, optgroup or select is disabled'); } const requested = select.multiple ? !this.selected : true; this.selected = requested; select.dispatchEvent(new Event('input', {bubbles:true})); select.dispatchEvent(new Event('change', {bubbles:true})); if (!select.isConnected || !Array.prototype.includes.call(select.options, this) || this.selected !== requested) { return {selectionConfirmed:false}; } return {selectionConfirmed:true, value:select.value, selectedIndex:select.selectedIndex}; }";
```

`Emulation.setFocusEmulationEnabled` emulates document focus for clicking and
typing, not tab/window activation. A mouse gesture's plan enables it before the
press/release pair. The debugger detaches between plans unless a focus hold keeps
it. `DOM.focus` focuses the typed element;
both methods are input-guarded. The browser adapter's `scroll` action is also a
`cdp` plan, not a separate extension action: a ref scroll sends
`DOM.scrollIntoViewIfNeeded` for that node in its verified frame, and a page
scroll sends it for the root element with a `rect` the size of the viewport,
offset by the requested amount, so Chrome scrolls the page natively. Chrome
acknowledges synthetic wheel input to a background tab without moving it, so
scrolling does not use `Input.dispatchMouseEvent`. Unscoped
`Page.getLayoutMetrics` steps before and after report the top page's position
and content height. The scroll dispatches no input events, and the plan is
input-guarded like any other, so it requires the last read's interaction epoch
and never moves it. The stricter user-
frame filter, site/redirect authorization and risk classifier remain the adapter's
responsibility, not raw-CDP permission conferred by a plan.

### Checked text edit

From contract 46, ordinary text goes into a field with one `Extension.editText` command
instead of a key event for each character. Under an older contract the extension refuses
it as `unsupported_cdp_method`, like any unknown method, and cerebellum sends keys.

`params` is exactly `{backendNodeId:<positive safe integer>, text:<string>,
replace:<boolean>}` with a complete frame scope. `text` has 1 to 10,000 characters, valid
UTF-16, LF line breaks and no other U+0000-U+001F control. The plan has exactly two commands
in the same scope, `Emulation.setFocusEmulationEnabled` and this one, with a
`navigation_guard`, `interaction_epoch` and `observer_continuity`. Anything else refuses as
`invalid_command` before attaching. The caller names no world, object, selector or
function.

**The world.** The function runs where this extension's content scripts run, because the
sentinel is there. `Frames` collects `Runtime.executionContextCreated`,
`executionContextDestroyed` and `executionContextsCleared` for each debugger session of
the attachment. A context counts only with `auxData.type` `isolated`, `isDefault` false,
the frame's CDP id and the origin `chrome-extension://<own id>`. Its name never counts. No
such context within 250 ms, more than one, or one that ends before the edit refuses as
`observer_unavailable` with `input_dispatched:false`.

**The checks.** All checks of a guarded key apply: membership, claim, interaction counter
and continuity, painted frame, popup rules, and a mark that the sentinel acknowledged.
Then `Runtime.callFunctionOn` runs `checked-edit.mjs` once, with the text as an argument
value. In one synchronous task, the function:

1. asks the sentinel whether this is the current unused edit mark, its document and
   sequence are unchanged and it hasn't expired, and checks that the field is
   connected, isn't a credential or payment field, is writable and has the focus. A
   password type, an `autocomplete` token or a word in the field's name or id marks such
   a field, by the lists in `classification.rs`, which a test compares;
2. checks that it can edit this kind of field: a visible text or search input, a
   textarea, or an editing host with only text, line breaks and plain `div` lines, and
   no other control of its form for a password, one-time code or payment card;
3. refuses a text that would exceed `maxlength`;
4. selects the field's content to replace it, or puts the caret at its end;
5. dispatches one cancelable, untrusted `beforeinput` with the text, because
   `execCommand` sends none;
6. repeats the checks and compares content, selection, and the attributes of the field
   and its form with those from before step 5;
7. calls `document.execCommand("insertText")` once, which keeps Undo;
8. compares the whole content with the expected one, and checks the focus again.

In an editing host, content is compared line by line. Where the style collapses
spaces, a no-break space counts as the space that Chrome writes it for.

**The answer** is `{result:{value:<word>}}`:

| Word | Meaning | `input_dispatched` |
| --- | --- | --- |
| `verified` | the field holds the expected text and has the focus | true |
| `unsupported` | step 2 refused: no selection, event or edit happened | false |
| `too_long` | step 3 refused: no selection, event or edit happened | false |
| `not_writable` | the field is disabled or read-only: no selection, event or edit happened | false |
| `stopped` | another check before step 5 failed: the page never got the text | false |
| `unconfirmed` | the page got the text, and nothing more is certain | true |

From step 5 on, the page has the text. If it cancels `beforeinput` or changes the content,
selection, focus or field during it, the function writes nothing, but the answer is
`unconfirmed`, even while the field is unchanged: the page may still write the offered text
in a later task. An exception after step 5, any other value or a failed command after
sending is `unconfirmed` too. No answer, refusal or log contains the text. After `verified`,
the extension reads the focus once more and refuses as `type_focus_not_ready` with
`input_dispatched:true` if it has left.

Cerebellum continues with keys only after `unsupported`, on the same focus hold and
after checking the field again. So for a field beside a sensitive control, the checks for
keys decide. `too_long` and `not_writable` reach the agent as `refused` with the reasons
`type_field_limit` and `type_field_not_writable`, `input_dispatched:false` and no page. It never sends an edit twice and never sends keys after any
other answer. It doesn't try the edit for an empty text, a tab, an input type other
than text or search, or a line break in a single-line input.

**Attribution.** The mark allows one edit. While `execCommand` runs, the sentinel
attributes to it each trusted `input` with an `inputType` whose exact target is the field.
Every other event counts as the person's, and so does every event before and after,
because no mark expectation covers it. Chrome sends an `input` for each line, so a
run of them is one history entry and one step of the sequence; a long text can't push
the person's events out of the history. An event that isn't the edit's own makes the
answer `unconfirmed`.

## Group and interaction boundaries

Membership is one of the extension's recorded **group ids**, not a matching
title. The extension makes at most one group in each window, for the tabs handed
over there, and never moves a handed tab to another window. A membership event is
a reason to look the tab up, not a verdict: a tab found in any recorded group
stays handed over with its handle and claim, and one found in none is withdrawn,
even if it then lands in another recorded group. Plans wait for such a lookup. A
group the person moves to another window keeps its id and stays recorded. A
new background tab remains ineligible until `tabs.group` succeeds. The extension
rechecks group and route before attach, before every modifying step, after every
command, before returning content, and before every reply chunk. Withdrawal
cancels active work and invalidates its handle.

An isolated-world sentinel is injected only into group members. It reads no page
text, URLs or field values, and persists between debugger attachments. (The checked edit
runs beside it and reads the one field it edits; none of that leaves the page.) Both CDP
and physical events can be trusted. Since revision 31 an event is attributed only
from an explicit CDP stamp or as a directly derived event of an attributed stamp.
Attachment, field matching alone and notification order do not establish origin.

Before each mouse, key or insertion command, the worker sends the target frame's
sentinel a unique `mark` and awaits acknowledgement. If it cannot get a valid
acknowledgement within one second, it refuses `observer_unavailable` and sends no
input for that command. If the plan has not already sent input, the refusal has
`input_dispatched:false`. The owed cleanup release above is the sole exception.
As soon as the command returns, the worker sends `close` for that particular
mark. A new mark replaces an older one, and a sentinel expires unused expectations
after 30 seconds, as long as the worker waits for a command, even if the close is
lost. A page can take seconds between two events of one click, in its own handlers
or on a busy computer, and a mark that expired there made the rest of the click
look like the person's. Time doesn't tell the events apart; the stamp does.

For each mouse or key command, the worker overwrites the CDP `timestamp` with
a backdated stamp, in Unix seconds. The candidate backdate is the smaller of
30 seconds and the last accepted sample's document age minus 200 ms. The worker
may move the candidate forward to keep the match windows of recent stamps
disjoint: twice the window plus 1 ms (5 ms normally, 65 ms on Windows). The
sentinel checks the gap again for consecutive marks in its frame. The worker
never sends with a backdate under one second and allows a further 32 ms on
Windows in case the renderer's wall clock lags behind. A young frame or a
rapid batch of input may need to wait for the backdate to reach that floor. The
worker waits and checks again that no new interaction changed the page's epoch.
If the action deadline leaves too little time, it refuses as
`observer_unavailable` before sending that command.
The acknowledgement must confirm the document and an age no smaller than the
sampled age. When the mark arrives, the sentinel converts the stamp to the
document's timeline by subtracting the live offset `Date.now() -
performance.now()`, and requires a nonzero `timeStamp` within 2 ms, or 32 ms on
Windows from extension revision 44. The worker asks Chrome for its platform
once and sends the window with the mark. The sentinel uses 2 ms unless the mark
specifies a finite number from 2 through 32 ms. Chrome 152
and later convert the CDP stamp at dispatch with the browser's live wall and
monotonic clocks, so the agent's event lands at the stamp minus that live
offset. Chrome 151 and earlier used an offset fixed once per browser process;
there the agent's events miss after a sleep until Chrome restarts, which stops
the plan.

`Date.now()` is floored to whole milliseconds, so the sentinel reads the offset
where `Date.now()` ticks over to the next millisecond. Each turn reads
`performance.now()` and then `Date.now()`; when `Date.now()` has advanced by
exactly one, it reads `performance.now()` again and takes that difference. The
tick happened between the `performance.now()` read before the last unchanged
`Date.now()` read and the read just after the changed one. The sentinel accepts
the tick only when those two reads are at most 0.2 ms apart, so a thread
preempted between them cannot move the offset by the preemption. The error is
then at most 0.2 ms plus Chrome's clamping of `performance.now()`. Any other
change of `Date.now()` is a wall clock step, not a tick. With no clean tick
within 3 ms of `performance.now()`, the acknowledgement refuses the stamp and
the worker refuses `observer_unavailable` before sending that command.

Revision 33 subtracted `performance.timeOrigin`, which Chrome fixes when the
document is created: after a sleep, a wall clock step or hours of clock
slewing, every stamped event in an older document missed. Revision 32
subtracted the floored `Date.now() - performance.now()`, up to 1 ms off.
Windows Chrome re-reads the system clock in each process only every 60
seconds. During a clock slew these reads can disagree even when the worker just
marked the event, so Windows needs the wider match window. A clock step bigger
than that can still make the agent's events miss for up to a minute.

A `timeStamp` of zero is never a match: Chrome clamps events before the
document's time origin to zero, which is not
evidence. The chosen backdate and sampled frame age may appear in probe diagnostics
only, not in product replies.

| CDP input | Observed kinds with a stamp |
| --- | --- |
| Mouse movement | None |
| Mouse press/release | `pointerdown` and `mousedown`, or `pointerup` and `mouseup`, at the declared point and button |
| Left mouse release, click count one or two | Also `click` |
| Wheel | `wheel` at the declared point |
| Key-down or key-up | `keydown` or `keyup` with the declared physical `code` |
| `char`, or the text half of `keyDown` | `keypress` |

Each kind in a command's mark consumes its expectation at most once; a newer
mark does not reuse the stamp. Pointer coordinates are compared in
frame-local CSS pixels with one pixel of rounding tolerance. Browser zoom and
the device pixel ratio are not additional multipliers: CDP input and DOM client
coordinates are both in CSS pixels. A child in the same rendering session needs
its frame origin subtracted; a cross-origin child in its own session starts with
local coordinates. The worker takes the time that the plan has left to read them.
If Chrome doesn't answer by then, it refuses `observer_unavailable` before sending
the command; only an owed cleanup release goes out without a mark, once 250 ms
passed. If ancestor geometry or the visual viewport prevents an exact conversion, the worker declares no pointer expectations, so its own events may
stop the plan. Touch, cursor movement, and focus/blur aren't attributed; trusted
`touchstart` and `touchend` count as input, but cursor movement, focus/blur, tab
activation and window focus are not observed as input.

Typing with keys sends one Unicode scalar per `char`, preserving the scalar sequence even
when a grapheme takes several events. A tab or line break instead uses a stamped
`rawKeyDown` with the neutral `Unidentified` key, no text or code, and exactly
one editor command (`insertTab` or `insertLineBreak`), followed by its stamped
`keyUp`. CRLF and lone CR each become one line break. Chrome can submit a
single-line form even for a neutral `insertLineBreak`. From revision 32, the
isolated-world focus check that verifies the bound target also checks its kind:
a line break sends neither key to a focused `input`. The pair returns two empty
command results and does not by itself set `input_dispatched`. Focused textareas
and contenteditable targets keep the pair. Other U+0000–U+001F controls are refused
before input. `Input.insertText` carries no stamp and its events count as the person's.

Chrome answers some events with a click of its own on another element: a click on
a label clicks its control, Enter clicks a focused link, Enter and Space click a
summary, an arrow key clicks the next radio button. That click is trusted and has
the `timeStamp` of the event that caused it. So one `click` with the command's
stamp is the agent's too, if it directly follows an event that was matched to the
same mark, and has the declared point (mouse) or `detail == 0` (keyboard). A page
can't set the `timeStamp` of an event, and `label.click()` from a script gives an
untrusted click.

A plain `input` on a checkbox or radio is never observed. Chrome sends it as
trusted for every change, also when a script calls `checkbox.click()`, which a page
may do at any time. A person's change always has a `click` as well, which counts. On
any other control a plain `input` counts, since it can be the only sign of a choice
in one of Chrome's own windows, such as a color or an option.

Text edited by a page's `document.execCommand` sends a trusted `input` with an
`inputType` but no `beforeinput`. It is the agent's only directly after a stamped
event of its mouse command, in the same task. What a person types, pastes, drops
or dictates has a `beforeinput` first, which ends that chain. An edit in a later
task, or in answer to a key, counts, because nothing tells it from a person's.

`dblclick` derives from a matched stamped `click` on the same target. Editing
events, native control edits and keyboard `click` must follow a matched stamped
keyboard event, with no intervening observed event between the anchor and its
derived events. They must arrive before the MessageChannel task clears the
anchor, match the declared kind once, and match the element focused when the
anchor was observed (or the exact default submit button for implicit Enter).
A keyboard click must have `detail == 0` and uses these derived-event rules
whether it carries the CDP stamp or a current timestamp. An edit must have the declared
`inputType`. The anchor must not be `defaultPrevented`, nor may the matched
`beforeinput` for a text `input` have been prevented. The sentinel reads these
flags on the original events when the derived event arrives.

Chrome's `insertTab` command emits `input` without `beforeinput`. Its single
`input` must immediately follow the unprevented stamped neutral `keydown`
in the same task and on the bound focused target, with `inputType` `insertText`
and `data` exactly U+0009. The sentinel compares the tab in memory and never
stores event data. `insertLineBreak` still requires a matched, unprevented
`beforeinput` of type `insertLineBreak` before its `input`.

A `keypress` anchors text editing. Backspace and Delete can emit editing events
after `keydown`; Enter can edit or activate the focused button or link, or the
form's exact default submit button, also from a focused checkbox or radio. An implicit submission can have a line-break
`beforeinput` on the focused field immediately before that click, without an
`input`. The Enter click ends that derived-event chain. A plain value `input`
is expected only for an unmodified, guarded
ArrowDown on a bound, enabled horizontal LTR native range without a datalist,
with a default or unit step, integer bounds, and an integer value above its
minimum. The isolated focus sample proves the decrement and checks again after
the mark acknowledgement. Every other plain value edit from a navigation key
stops the plan, even if Chrome produced it. These checks do not guarantee that
the agent's ArrowDown changes the value. Page script still runs after the final
check, so it can turn the key into a no-op, for example by moving the value to
the minimum or disabling the range. The declared slot for a plain
value `input` then stays open until the next observed event clears the
`keydown` anchor. This is the same limit as the page capture listener residual
described below, after the back-forward cache paragraph.
Space can emit a `click` on a focused button, checkbox or radio. Only a `keyup`
matching the command's stamp can anchor it; focus is bound at that key-up, not
carried over from key-down. Tab, Escape and other non-text keys declare no defaults.

The sentinel matches and consumes at event time. Expected fields stay in
extension memory for the mark's lifetime, and the bound elements and event
objects stay only until the anchor is cleared. History and
notifications contain only sequence, observation time, kind and, for a
consumed expectation, its opaque mark ID. In the probe build only, the worker
sets `diagnostics: true` on its marks, and while the latest mark carries it
an unattributed event also carries a closed miss
code: `no_mark` (no mark was open), `undeclared` (no open expectation of its
kind), `fields` (code, key, button or point differed), `stamp` (outside the
stamp window), `derived` (the anchor, target or derived-event rule failed) or
`no_anchor` (the anchor was already cleared). While a mark with a stamp is
open, misses and events credited by their stamp carry `offsetTenthsMs`, their
`timeStamp` minus the stamp in tenths of a millisecond, clamped to one minute.
Outside the probe,
history never times the person's events against the agent's marks. The worker
writes the miss fields only to the probe build's `input_unattributed`
diagnostic, for an event counted during a plan, and never to a reply. The worker credits only a
mark it dispatched in the current action for that frame, sentinel identity and
continuity. Missing history refuses input rather than hiding it. Cause codes
stay `input.<event>.<main|subframe>`.

A back-forward cache restore gives the sentinel a new observation identity and
closes any pending mark even if Chrome reuses the document ID. A fresh read is
required before more input.

The stamp residual is a trusted physical event timestamped at the exact
backdate (within two milliseconds) but delivered only when the command is
marked. The acknowledgement shows the renderer was responsive at mark time. For
the page edits above, it is a person's edit without a `beforeinput`, such as
Chrome's autofill, that lands between the agent's event and the end of its task.
An earlier page capture listener can still stop a trusted event from reaching
the sentinel's window listener: isolated worlds share DOM event delivery.
Detection is not an atomic stop. CDP can race input, and an owed release can
finish a click even after the plan has stopped.

Non-agent main-frame navigation still invalidates freshness; agent Page
navigation is excluded. A child frame's
navigation does not count: page script, input inside a frame (already counted
by that frame's sentinel, since every live frame must answer a sample) or the
back button walking a frame's history start it, and its new document changes
continuity when it commits.
Missing observer/frame coverage and changed document identity invalidate input.
A dropped message reply can be sampled once more in the same Chrome document.
Only the existing observer with a continuous event sequence preserves the saved
input baseline. Unavailable replies in revision 10 carry a closed
`observer_problem` code explaining the failed check, not a URL or page value.

**Sentinel lifetime across extension reloads.**

Current Chromium gives a reloaded extension a **new isolated-world id**, even
when its extension id is unchanged: the
[unload handler](https://chromium.googlesource.com/chromium/src/+/main/extensions/renderer/dispatcher.cc)
explicitly removes its isolated-world mappings so a reload gets a new id.
[`RemoveIsolatedWorlds` and `GetOrCreateIsolatedWorldForHost`](https://chromium.googlesource.com/chromium/src/+/main/extensions/renderer/isolated_world_manager.cc)
erase the old entries and allocate the new id, which
[`ScriptInjection::InjectJs`](https://chromium.googlesource.com/chromium/src/+/main/extensions/renderer/script_injection.cc)
passes to Blink. Together with Chrome's
[isolated-world execution model](https://developer.chrome.com/docs/extensions/develop/concepts/content-scripts#work-in-isolated-worlds),
this means a new injection does not share the orphan's JavaScript global. An old
world's installation marker therefore cannot block installation in the new one.
These sources do not establish whether old-world listeners survive unloading.
If they do survive, they remain in the old world, not the new injection's global.

The sentinel removes its input and message listeners and clears its own marker
when its captured runtime loses its id or `sendMessage` throws synchronously.
An asynchronous delivery rejection alone does not establish context invalidation.
As a defensive same-world reinjection guard, the marker carries a liveness
function tied to the installing runtime rather than a boolean. A new injection
keeps a live sentinel, but replaces an invalid or legacy marker. The marker and
liveness function are private to the isolated world, not protocol fields.

Successful AX/DOM content reads or screenshots with live observer coverage establish
an input baseline. Input plans must supply that read's `interaction_epoch`; status/open/claim, a
refused input, and reconnect do not create a baseline. Epochs are checked before
**each** modifying step. Reconnect clears baselines even if numeric interaction
epochs happen to coincide. Snapshot/ref scoping must also include route, tab,
user-browser target and `connection_epoch` in cerebellum's user-browser adapter.

Plan refusals use the bridge's `refused` message. Its `reason` string encodes JSON
`{"reason":<machine reason>,"remedy":<human remedy>,...}`. `remedy` is present only
when it says more than the reason: for every other reason cerebellum has one text
in `crates/cerebellum-core/src/refusal_text.rs`, and a test fails for a reason
without one. `cancelled` names the event that ended the plan as `cancel_cause`, if
it is known: `tab_closed`, `tab_left_group`, `tab_replaced`,
`debugging_ended_by_person`, `debugger_detached` or `tabs_released`. An
`interaction_epoch_changed` refusal names what counted as `interaction_cause`, from
contract 43 on (see the CDP replies above). An `extension_error` from a command
that the extension sent on its own carries `command_error`, like `cdp_error`.
The enclosing terminal frame carries prior-input and detach
metadata; partial results are never returned on a plan refusal.

## Popup disposition and explicit limitation

Prefer `open_tab` with `url` and `opener_tab` for links known to open a new tab.
It uses `tabs.create({active:false,openerTabId,windowId})` followed by
`tabs.group({groupId,tabIds})`; `groupId` is not a tabs.create property. This path
does not activate a tab/window. The group is the opener's. Without `opener_tab` it is
the group of the tab this route used last, else the group used last by anyone. If no
group is recorded, Chrome picks the window and the tab gets a new group there.

Script-created popups that an agent's input on a claimed opener causes are caught
through `tabs.onCreated`/`webNavigation.onCreatedNavigationTarget`, put into the opener's
group immediately, which moves a popup in a window of its own to the opener's
window, and inherit the claim of the route whose input opened them, only
while that route still holds the opener. The extension attributes a new tab to
the agent only when Chrome reports it while a CDP plan from the claiming route
has dispatched input to the opener and is still attached. A tab the person opens
from a group member (a link click, "open in new tab") never inherits a claim and
is not grouped, activated or restored by the extension; if Chrome itself places
it in a Fonso group, it is adopted as an unclaimed handed tab, and an agent
must `claim_tab` it. If a popup activates, the extension restores the
remembered active **tab/window ids only** and returns
`popup_activated_briefly:true` on the opener's next CDP reply. It remembers the
initial active ids and subsequent activation/focus events, never retaining or
returning outside-tab content or handles. This is a narrow owner-approved exception
to strict no-focus-change: transient activation **can happen**, and focus restoration
is best effort if the remembered tab/window was closed. It is not the original
G10 guarantee of zero transient focus changes. Popups from outside openers are
never grouped, read, driven or restored by the extension.

## Bounded replies

The complete escaped native JSON envelope must fit 1 MiB. Larger results use
`reply_start {bytes,input_dispatched}`, zero-based ordered
`reply_chunk {sequence,data}` strings, then
`reply_end {input_dispatched,detached:true}`. Chunks contain at most 128 KiB of
UTF-8 data, are split at Unicode scalar boundaries, and their **escaped envelope**
is checked against 1 MiB too. Aggregate result JSON is at most 16 MiB. Transfer
yields between chunks so Cancel/withdrawal can stop it; no partial reply is valid
without reply_end. The debugger is detached before reply transfer, unless a focus
hold keeps it.
