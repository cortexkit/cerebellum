# Using your own Chrome

When a Fonso, your AI partner in Alfonso, calls `browser_use`, it works in its
own browser by default. Use `browser: "user"` to work in your signed-in Google
Chrome.

You need the Alfonso extension in Chrome and a
[registered native host](module/cerebellum.md#install-the-alfonso-extension).
You do not need to start the Fonso's own browser to hand over a tab.

## Hand over a tab and take it back

Hand over a tab with the Alfonso extension or move it into a **Fonso** group the
extension made. Each Chrome window gets its own Fonso group when you first
hand over a tab there, and handing over a tab never moves it to another window.
A group you made and named "Fonso" yourself doesn't count. Tabs outside the
extension's groups are not visible to the Fonso. You can take a tab back at any
time by moving it out of the group.

You can move a whole Fonso group to another window; its tabs stay handed over,
and the Fonso keeps working in them. If you instead drag a single tab to another
window, Chrome takes it out of its group on the way, so dropping it in the Fonso
group there hands it over anew, and the Fonso must claim it again.

The Fonso calls `status` with `browser: "user"` to find the short `tab`
handle, such as `t-bak3f9q2`, then uses `claim_tab` before working in that
tab. `status` also names the site each tab is on, such as `github.com`, never the
rest of its address. A Fonso should ask you before it claims a tab on a site it
wasn't working on. If the tab is missing, the Fonso should ask you to hand it
over, not guess the handle or use Chrome's numeric tab ID. After an extension reload
or update, your tabs stay in their group, but each gets a new handle: the Fonso
needs it from `status` and must claim the tab again. After a Chrome restart you
hand the tab over again. The Fonso and its programs share the claim. Ending a
program does not release it.

- `release_tab` takes the exact handle of a tab you handed over and the
  Fonso claimed. It moves only that tab out of the group and leaves it open.
  The Fonso can keep working in its other tabs. For example:
  `{"browser":"user","action":"release_tab","tab":"t-bak3f9q2"}`.
  If Chrome doesn't confirm the return, check `status` before doing anything
  else. Don't repeat the command or use `close` as a fallback.
- `open_tab` creates a background tab for the Fonso, in the group of the tab it
  is opened from, or else of the tab the Fonso used last. `release_tab` does not
  apply to it. It leaves the group, and stays open, when the Fonso uses `close`
  or its session ends.
- `close` with `browser: "user"` gives up all of the Fonso's claims in
  this session. It takes the tabs you handed over and the tabs it opened out of
  the group without closing them. If the session ends without `close`, the tabs
  you handed over stay in the group for the next Fonso.

Neither return action changes site permissions. In the Fonso's own browser
(`browser: "own"`), `close` ends the named browser session instead.

## Permission and freshness

In **your Chrome**, the Fonso uses your sign-in. Approving a site here does
not approve it in the Fonso's own browser, or vice versa. You can decline or
choose one of the permissions on the card:

- **Allow on [sites] for up to 30 minutes, without subdomains** covers only the same protocol, host and port. It ends
  early if Browser and Computer Use restarts. Closing Chrome alone doesn't end it.
- **Always allow** for an eligible HTTPS site on port 443 covers its domain
  and subdomains. For example, approving `https://shop.example.com` also
  covers `https://example.com` and `https://help.example.com`. An unusual
  port or a final dot limits the choice to the exact site. Workers aren't
  offered Always allow.
- **All public websites** appears under **Danger zone** only if enabled
  under **Your Chrome tabs** and the request qualifies. It covers Browse or
  Edit, never Full site access. It doesn't cover addresses without a domain name,
  such as `203.0.113.7`, addresses with a port of their own, such as
  `example.com:8443`, and anything in your own network; for those the Fonso asks.

Browse covers reading and ordinary clicks. Edit adds typing and changing
form fields. Actions the browser recognizes as saving, sending, posting or
submitting forms require Full site access. A site can save changes on a click
or keystroke. These limits apply to the Fonso's actions, not to how the site responds.

## Navigation and pictures

Following a link or redirect to another site needs that site's own approval.
For a page that only opens, Browse is enough, even if the click that led there
needed more. A request that sends data to the other site, such as a form
submission, needs the same level there as the action itself. If a site isn't
approved, Chrome stops the request before sending it and shows an error page.
The Fonso can't read that page, but it can navigate the tab away, or to the same
site once you approve it. Reloading the tab yourself also works.

In your Chrome, each card asks about one site, so an `open_grant` call there
takes one site. A batch of up to 256 sites works only in the Fonso's own browser.

During input or navigation and until the page and its
network traffic quiet down or the wait times out, the guard blocks page, frame,
and popup navigations to unapproved sites, including redirects. Popup rules match
the request initiator's host against the page the Fonso controls, its frames and
the granted hosts (including subdomains), not against a specific opener. The
rules allow exact granted origins, HTTPS destinations covered by a domain
grant, and destinations covered by an all-public-sites grant where one exists.
If the guard still blocks an approved site, the Fonso can ask you to open the
page and hand over the tab instead of requesting the same grant. For example,
Chrome's rule size limit makes the public-sites rules conservatively block DNS
labels of 32 or more characters, unless a domain or exact origin grant covers
the destination. Already-open tabs are excluded unless they are in a Fonso
group or were opened by the handed tab or one of its popups. During that brief
window, a new tab you open from any of those hosts can be affected too. The popup rules stay
armed after the debugger detaches, for about five seconds from the Fonso's
last input. That covers delayed popups while Chrome still recognizes the input.
Some blocks are not reported in the action reply: an error during debugger
teardown can arrive after the reply was decided, and an error between actions
does not identify which action caused it. Chrome does not identify which rule
or extension caused a blocked-client error. The session rules still apply.
The guard does not cover popup requests for which Chrome reports no matching
initiator. For example, an activated sandboxed frame with an opaque origin can
escape the host match if its sandbox allows popups. The handed tab's opener, if
outside the Fonso groups, may be excluded. There is also a brief setup gap for a
frame that commits a different host after the frame inventory is read and before
debugger interception is active. The guard does not cover prerendering, fetch,
XHR, beacons, or images. On cancellation the guard
rejects debugger-paused navigations still waiting for its approval before
detaching. After detach, only loads matched by the remaining popup rules are
stopped. Reading or acting on the resulting page or frame still requires its
site's permission. If a public DNS name resolves to a private or loopback
address, the request can still reach it (including through DNS rebinding).
The connected-address check for all-public-sites access refuses reads or input
after the document loads; it cannot protect the request itself.

If Chrome prompts after you update the Alfonso extension, open **`chrome://extensions`**
and accept the permission once. Chrome needs it to block unapproved requests
from popups during a Fonso's action.
An embedded frame needs its own site's permission for reading or input. Reads
name an unapproved embedded site in place of its content. Pictures blank those
frames, including animated content in an unselected tab. Under a permission for
all eligible public sites, a frame whose address is local or unknown is blanked
as well. If the page itself has such an address, no picture is taken. If the element
containing an embedded frame can move, the picture blacks out the containing
frame or the entire capture, even for a panned, zoomed view or a cropped region.
The screenshot may still be refused if Chrome cannot match the frame or verify
the capture. Geometry samples are not atomic with a screenshot: a
page that deliberately moves an embedded frame in sync with the capture can
still show it. Text reads mask some field values as a help, not a promise: a
picture can still show them.
Ambiguous or stale embedded frames are omitted from reads, with an
`[embedded frame not readable: ambiguous|stale]` marker and a partial-snapshot
flag; the top page and other readable frames remain available. Input into those
frames still refuses rather than guessing which frame to use. The same marker
and partial flag cover an iframe whose child was never discovered, whose read
failed or returned no content, or whose capture exceeded a limit. Credential and
payment fields still refuse typing in every frame.

Chrome shows a debugging bar during an action. The debugger detaches between
actions. If you interact with or activate a controlled tab, an old snapshot can
no longer authorize input: the Fonso must read again. A worker reconnect also
invalidates old snapshots; commands are never replayed.

### When an action can't be confirmed

Sometimes a click, key press or typing was sent, but its effect can't be
confirmed. This happens, for example, when the page replaces an embedded frame
during the click. The reply then says `outcome_unknown`, and the action must not
simply be repeated. Browser and Computer Use reads the page once and adds it to
that reply, so the Fonso can see what the page shows now. The page is read right
after the action, at most two seconds later, so it may not show the effect yet. If
the click or key loaded another page, it first waits up to two seconds until that
page can be watched for your input, and then reports an ordinary result. An
unchanged page doesn't prove that nothing happened, and a page can say anything
about itself. The outcome stays `outcome_unknown`. If the page doesn't show what
happened, the Fonso must not repeat the action; it reads the page again.

Like a snapshot, the read shows a site only if a current permission of the same
Fonso covers it. That can be a different permission from the one the action used.
The read sends no input, shows no permission card and doesn't bring Chrome to the
front.
Unapproved embedded sites are named, not shown. The Fonso can act on the controls
listed there; controls from the older snapshot stay refused if the page changed.

The reply has no page when:

- you used the tab after the Fonso's last snapshot, or opened another page in it.
  If Chrome doesn't show whether you or the page itself opened it, it counts as you
- the guard blocked the tab's page from loading, or the reply says that it blocked
  another load. If a field also lost focus, the reply names that problem instead
  of a blocked embedded page or popup, and can still show the tab's approved page
- the tab was returned, moved out of the group or closed, or the extension
  reconnected
- the action was cancelled or its time was nearly up
- the page now shows a site that isn't approved
- the action opened a link in a new tab that didn't load
- the read failed or took longer than two seconds

The Fonso then needs a new snapshot before it decides what to do. A page that
looks unchanged there is no reason to repeat the action either.

## Sign-in and confirmation

When a handed tab's page displays a credential prompt, or a button or link that
asks for a passkey or security key, reads and action replies can include
`needs_person: {kind, site}`. `kind` is `sign_in`, or `confirm` when the site
shows evidence of an existing sign-in. The Fonso should tell you and bring the
tab to you with `{"browser":"user","action":"present","tab":"…"}`. It should not
fill the form in or navigate away. Chrome is only brought to the front for this
handoff when the Fonso calls `present` explicitly.

While you have the tab, the Fonso can read it but its page actions refuse with
`human_in_control`. The handoff ends when a read or action sees the prompt is
gone, after 10 minutes, or when the Fonso calls
`{"browser":"user","action":"resume","tab":"…"}`. Both actions take `tab`, not `origin`.

The Fonso can't see passkey, Touch ID, security-key, or other Chrome or system
dialogs in reads or screenshots. If a sign-in click appears to change nothing,
the Fonso may be told that one of those dialogs is waiting; it should message
you, bring the tab forward with `present`, and wait.

## Snapshot completeness

Navigation confirms the committed document, not page or network settlement.
Unless the Fonso asks for `wait: "settle"`, navigation and snapshot replies
leave `settled` out. Snapshots make the same limitation explicit: a stable
document and interaction epoch do not prove that Chrome has finished loading the
accessibility tree. An empty AX response, or missing declared children when only
the document root was observed, refuses with `snapshot_not_ready` and `read again`.
Missing children beside observed page content instead produce a partial snapshot
with disclosure. A root with no declared children can be a legitimate empty page,
so it remains readable; the snapshot's remedy explains that the page may instead
still be loading and that absent controls should not be assumed unavailable.

Like own-browser snapshots, user snapshots report `truncated` and
`refs_truncated`. Accessibility-tree and actionable-reference limits (4,096
records and refs across all frames), hidden or replaced frame owners, and output
byte cuts mark the snapshot partial, with a remedy to read again before relying
on absent content. These flags describe the capture, not whether additional page
content might load later. They do not change site consent or add automatic retries.

## Development installation in normal Chrome

The installation and signing steps below are for macOS.

Use an unpacked extension for development. Branded Chrome 137 and later ignores
`--load-extension`; do not use that switch to install into your normal browser.

1. Build and sign the native messaging host and cerebellum using the fleet
   certificate (Team ID `5R5846NBPW`), not ad-hoc signing. See
   [`crates/cerebellum-native-host/README.md`](../crates/cerebellum-native-host/README.md)
   for `sign-host.sh` and the deployed identifiers. Build the small development
   installer once: `cargo build --locked -p cerebellum --example user_browser_probe`.
   Keep the signed host binary in a stable location.
2. Run `scripts/install-native-host.sh` with the absolute path to the signed host.
   It writes only Chrome's native-host manifest, under
   `~/Library/Application Support/Google/Chrome/NativeMessagingHosts/`.
3. Install the Alfonso extension with `scripts/install-extension.sh`. It copies this
   repository's `extension/` (without its tests) to
   `~/.local/share/cortexkit/cerebellum-extension`, replacing any earlier copy
   as a whole. When placing a staged cerebellum build, install the extension
   staged beside it instead, as `scripts/stage.sh` prints.
4. Open **`chrome://extensions`** in your normal Google Chrome.
5. Turn **Developer mode** on, click **Load unpacked**, and select
   `~/.local/share/cortexkit/cerebellum-extension`. Chrome lists the extension
   as **Alfonso**. Do not regenerate its
   manifest key: the key pins the extension id accepted by the native host.
   After each later install, click the extension's reload button there.
6. Start your configured cerebellum instance. The extension connects its native
   host automatically; use its toolbar button to hand over a tab when desired.

`status` reports the revision of the Alfonso extension Chrome is running. An older
extension can support some actions but not others. For example, returning a single tab
requires revision 36, while input and navigation require revision 38. From revision 39,
a click or typing also works on a page that reloads its data whenever it gets focus. If an
action reports `extension_outdated`, install the extension
that came with this build and reload it in `chrome://extensions`. A copy from the Chrome
Web Store updates by itself; **Update** on that page, in Developer mode, does it at once.
An extension newer than cerebellum keeps to what this cerebellum knows. Only revision 40
and older can't do that: with an older cerebellum they report `extension_newer`, and
then cerebellum needs the update.

Only Google Chrome is supported for this feature. The helper does not install
into Brave, Edge or Arc, modify browser profiles, launch a browser, or install
binaries. The extension's key is public: the bridge excludes unsigned
local impostors, but does not exclude same-user code that launches its own
signed Chrome with a lookalike extension. That stays so when the extension comes
from the Chrome Web Store.

## Isolated real-browser probe

The real-browser probe and its signing commands below are macOS-only.

The opt-in example `user_browser_probe` is for **Chrome for Testing**, not your
normal Chrome. It must run only with the operator's approval and against its
loopback fixtures. Never point it at a live Chrome profile or a live journal.

### Preparation (no live browser run)

The installer uses the prebuilt example's `--install-native-host` mode to write
through `private_fs`; it does not invoke Cargo, sign or copy binaries, write
backups, or edit the extension. If a custom Cargo target directory is used, set
`USER_BROWSER_PROBE=/absolute/path/to/examples/user_browser_probe` when invoking
the shell helper. The manifest name is `com.cortexkit.cerebellum.json`, type is
`stdio`, and its sole allowed origin is
`chrome-extension://ffbopfgglnaaeofdlccenjbaclhhfemi/`. Redirected (symlinked)
manifest paths are refused.

The real probe needs **Chrome for Testing 155.0.8059.39, mac-arm64**, the version
pinned by the `chrome-for-testing-parent-probe` development feature. Stock CfT
has an ad-hoc loader signature, so the production host does not admit it. This
feature is weaker than Google's production certificate check: it pins the
loader cdhash, not dynamically loaded frameworks. Do not use it in a shipped
build; see
[`PEER_ATTESTATION.md`](../crates/cerebellum-macos/PEER_ATTESTATION.md).

Build the two probe artifacts, then sign them with the fleet development
certificate. The example acts as the scratch cerebellum server, so it must be
signed with the **`ck-cerebellum`** identifier, not its example filename:

```sh
cargo build --locked -p cerebellum --example user_browser_probe \
  --features chrome-for-testing-parent-probe
cargo build --locked -p cerebellum-native-host \
  --features chrome-for-testing-parent-probe
bash crates/cerebellum-native-host/sign-host.sh \
  target/debug/ck-cerebellum-native-host '<fleet signing identity>'
codesign --force --options runtime --timestamp \
  --identifier ck-cerebellum --sign '<fleet signing identity>' \
  target/debug/examples/user_browser_probe
```

No installation into normal Chrome is needed for the probe. It writes manifests
only beneath its scratch user-data directory and scratch HOME (including CfT's
`Google/ChromeForTesting/NativeMessagingHosts` location). The socket is selected
by the inherited `XDG_DATA_HOME`, not `XDG_RUNTIME_DIR`: the probe verifies the
resolved `data/cortexkit/run/cerebellum/user-browser.sock` stays beneath the
scratch root before binding. It uses an isolated in-process `Planes` instance,
not a running daemon or the operator's journal. No profile or journal path is
accepted as an argument.

### One-command approved run

**Ask the operator before this command.** Budget: **180 seconds plus up to
3 seconds of cleanup**. It is a headed browser, launched with
`--no-startup-window`; the harness never activates Chrome, a tab or a window,
and never restores focus. **Chrome startup on macOS might still front a window;
this harness cannot guarantee it will not. Such a change fails the probe.**
Keep your current app and focus unchanged during the run. Foreground pid is
sampled every 10 ms, so this is sampled evidence, not proof against an arbitrarily
short transient. The probe also watches Chrome tab/window activation events.

```sh
target/debug/examples/user_browser_probe --approve-local-probe \
  --chrome '/absolute/path/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing' \
  --native-host "$PWD/target/debug/ck-cerebellum-native-host" \
  --extension-dir "$PWD/extension"
```

All generated directories are private and under `/tmp` (on macOS,
`/private/tmp`). Only loopback fixtures are navigated; no external URLs or
operator tabs are used. A scratch consent relay validates the production card's
browser target, exact fixture origin, wording and `allow_once` choice before
answering. No phone, live consent channel or standing permission is needed.
It prints a **PASS/FAIL line per check** and exits nonzero on a failed check.
Every failed acceptance check also prints the last reply's outcome, reason, ask
count and a UTF-8-safe prefix of at most 400 bytes of `state_text`. Text is
withheld unless the probe's own CDP observer confirms that every page target is
one of its two loopback fixtures; failed or unknown target checks never expose
other page text.
After a failed check it also prints the extension worker's console, exception
and log events (the observer enables CDP `Runtime` on the worker) and each
probe-build native host's recorded exit reason, read from
`native-host-exit.log` beside the scratch socket before anything is cleaned up.
The last line reports process and scratch cleanup on its own, separate from the
checks' verdict.

Checks cover opening an Agent tab, per-site consent, allow-once expiration,
snapshot, click and type with independent fixture beacons, an unrelated
outside-group tab's invisibility/refused read/survival, no activation, and
`chrome.debugger.getTargets()` showing no attached Agent page between actions.
After a click, the probe waits up to two seconds for the beacon, then briefly
attaches its own test-browser CDP session to the unique Agent fixture page to
read the page-local click counter. On failure it prints that counter and the
beacon count, `document.visibilityState`, `innerWidth`/`innerHeight`, the button's
bounding rectangle and `document.hasFocus()`. This separates input missing the
button from the handler running but its beacon not arriving. The observer
detaches before the next action; it never dispatches Agent-page input or stands
in for `browser_use`.

For worker loss, the observer uses CDP `ServiceWorker.stopWorker`, verifies the
old worker/connection disappeared, and explicitly wakes the registration with
`ServiceWorker.startWorker`. The production native connection must acquire a
new epoch; old handles must refuse and fixture readback must show no replay.
This tests kill-and-wake reconnection, **not automatic alarm timing**. After a
reconnect, agents need new handles and fresh authorized reads.

The supervisor owns only the process group it spawned. It terminates/reaps that
group and also checks for detached helpers carrying the run's random scratch
path, with a kernel process-generation recheck before signalling. It removes
scratch state on success, failure, timeout, Ctrl-C and SIGTERM. SIGKILL of the
supervisor or a machine failure cannot execute cleanup. Cleanup failures are
reported rather than silently accepted.

The local fixtures deliberately do not open popups. Script-created popups are
not a no-focus guarantee in the current extension: its narrow recovery can
restore remembered tab/window focus after a transient activation. That known
limitation is outside this probe's top-level click/type checks.

### Offline verification without Chrome

```sh
cargo run --locked -p cerebellum --example user_browser_probe -- --self-test
bash -n scripts/install-native-host.sh
scripts/install-extension.test.sh
bash scripts/rust-test-gate.sh
```

The explicit self-test runs 35 portable checks (36 on macOS, including process-
group and directory cleanup) with driver doubles, scratch manifest fixtures and
real loopback HTTP socket controls. It uses no Chrome, native bridge socket,
durable journal or live profile. Its
negative controls deliberately fail named acceptance checks; the final named
self-test results distinguish these expected refusals from a test failure.
It does not substitute for the operator-approved real run. Passing doubles must
not be reported as a passing real-Chrome probe.

Primary references: [native host locations and framing](https://developer.chrome.com/docs/extensions/develop/concepts/native-messaging),
[user-data directory overrides](https://chromium.googlesource.com/chromium/src/+/main/docs/user_data_dir.md),
[`chrome.debugger` targets and attachment](https://developer.chrome.com/docs/extensions/reference/api/debugger),
and [CDP ServiceWorker control](https://chromedevtools.github.io/devtools-protocol/tot/ServiceWorker/).
The headed launch, native-manifest discovery and worker-control sequence still
need validation on the pinned CfT build; the harness fails closed if any is
unavailable, with no fallback to the person's profile or socket.
