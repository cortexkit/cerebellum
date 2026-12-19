# Browser and Computer Use

Browser and Computer Use lets agents use a web browser and the desktop apps on your computer on your behalf, with you approving what they may do. An agent can work in a browser of its own, in Chrome tabs you hand it, or in the apps on your screen. Apart from reading public web pages in its own browser, an agent needs your approval for each site and each app, and some things are refused outright, whatever you approve.

## What it does

- **Gives each agent a browser of its own.** It starts your installed Chrome with a separate profile for each agent, so a sign-in you set up there stays there and never mixes with your own browsing. The agent can open pages, read them, take screenshots, scroll, click and type.
- **Works in your own Chrome when you ask it to.** With the CortexKit Chrome extension installed, you hand a tab to an agent and take it back. The agent sees only the tabs you hand over and the tabs it opens itself.
- **Uses desktop apps.** It reads an app's window through the system's accessibility interface and acts on it: pressing buttons and menu items, writing into fields, typing, sending key shortcuts, opening apps and waiting for something to appear. Most of this happens without bringing the app to the front.
- **Takes over the mouse when you allow it.** For the few things that need the real pointer, an agent can move, click, drag and scroll where the platform supports it (see below). Once it sees you touch the mouse or keyboard, it sends nothing further.
- **Hands sign-ins to and from the Credential Vault.** You can sign in to a site in a fresh, empty browser window and have the signed-in session saved in the vault, and an agent can fill a sign-in form in its own browser from a login saved in the vault without ever seeing the password.
- **Keeps an audit journal** of every action, written before the action runs, without the text typed or shown on screen.

In both the agent's browser and the Chrome tabs you hand over, a click, typing or a key press reports what changed in the page outline: `+` new, `~` changed and `-` gone. A new document gets a new outline. The report is limited to 4 KB and withholds credential and payment field values. If the page is still settling, the reply says so. A text snapshot shows an open modal dialog first, with its text and controls expanded.

Screenshots fit within 1568 pixels on their longest side and 1.15 megapixels. A pixel click uses the coordinates and dimensions of the image the tool delivered. To see more detail, the agent can capture a smaller region of a prior screenshot and click using that region image's own coordinates.

Other modules it works with:

- **Agent Coordination** is how agents reach it: agents get its two tools, one for the browser and one for desktop apps, through Agent Coordination.
- **Approvals** shows its approval cards, and you answer them there.
- **The vault** receives the signed-in sessions it captures and supplies the saved logins it fills in.
- **Chat Views** shows each browser and desktop action as a row in the conversation.
- **Agents and Projects** supplies each agent's name and picture, which it shows on the agent's cursor.
- **Automations** can run browser and app actions in a flow, within approvals you have already given, since nobody is there to answer a card.
- **Backup and Restore** includes its journals and approvals in backups, and leaves out the agent browser profiles because they hold signed-in sessions.

## How to use it

### Let an agent browse in its own browser

1. In Settings, choose **Automatic** under **Agent browser** and restart Browser and Computer Use if you changed the setting. Install Google Chrome Stable if it isn't already installed.
2. Ask the agent to do something on a site. When it needs your approval for that site, an approval card appears in the CortexKit apps.
3. Choose how long the approval lasts, or decline.

Reading public pages and following ordinary links in the agent's own browser doesn't ask. Anything that makes a lasting change, signs in, pays, or uses a site that isn't on the public internet always asks.

The agent's browser closes by itself after a period without agent activity (see `/browser/browser_idle_timeout_ms`).

### Hand a tab in your own Chrome to an agent

1. Install the CortexKit Chrome extension (below).
2. In Chrome, click the extension's toolbar button, **Hand this tab to Agent / take it back**, or right-click the page and choose **Hand tab to Agent / take it back**. The tab joins a blue tab group named **Agent**. You can also drag a tab into that group.
3. If an existing approval does not cover the site and action, the agent asks for permission. Approving a site in your Chrome does not approve it in the agent's own browser, or vice versa.

Chrome shows a debugging bar while the agent acts. To take a tab back, click the toolbar button again, drag the tab out of the **Agent** group, or close it. Tabs outside the group are invisible to the agent. When the agent is done it releases its tabs, but it never closes your tabs or quits Chrome.

If you click or type in a tab the agent is working in, the agent has to read the page again before it can act.

### Install the Chrome extension

The extension works with Google Chrome only. It isn't in the Chrome Web Store yet, so you load it as an unpacked extension. Each release for a platform where "Your Chrome" is available (see the platform table below) includes it as `ck-cerebellum-extension-<platform>.zip`.

1. Unzip the extension into a folder you will keep.
2. Register the connection between Chrome and CortexKit by running `ck-cerebellum-native-host --register` (see Commands).
3. Open `chrome://extensions` in Chrome.
4. Turn on **Developer mode**, click **Load unpacked**, and choose the folder from step 1.
5. After installing a newer copy, click the extension's reload button on the same page.

Chrome 137 and later ignores the `--load-extension` command-line switch, so don't use it to install the extension.

### Approve a site or an app

Approval cards appear in the CortexKit apps. A site card says how far the agent may go on that site: reading pages, clicking ordinary links and buttons, filling in forms and other changes that can be undone, or making lasting changes. The choices are:

- **Allow on** the site **for 30 minutes**
- **Always allow on** the site
- **Allow on all sites for 30 minutes** or **Always allow on all sites**, marked as risky. These are offered only for public sites and only when the action makes no lasting change and involves no sign-in or payment form. Sign-in and payment pages still ask.
- **Don't allow**, which is also what happens if the card expires unanswered

Cards for your own Chrome offer only the per-site choices.

An app card asks to **Allow access to** the app, for reading and acting inside it. Depending on the agent, it offers **Use** the app **for 30 minutes** or **Allow this call once**, **Always allow** the app, the whole computer for 30 minutes or always (marked as risky), and **Don't allow**. If an app's code signature changes after you approved it, the card says so.

### Approve a mouse takeover

Moving, clicking, dragging and scrolling with your real pointer need the **Allow mouse and keyboard control** card. **Allow this takeover once** covers that one action only; the next one asks again. Each pointer action is checked on its own even under a longer approval, so an approval never lets an action repeat by itself.

Once a takeover sees you touch the mouse or keyboard, it sends nothing further, and nothing is sent if you used them in the last second. It then tries to release any button it was holding; on Linux X11 that release can fail (see below), and the result is reported as unknown.

### Hand a sign-in to the agent

When an agent reaches a sign-in page in its own browser, it can hand the window to you. The browser comes to the front, you sign in, and the agent takes the page back when it sees the sign-in finish, when the agent resumes, or after 10 minutes. While you have the window, the agent can't act in that browser.

To save a sign-in in the Credential Vault, an agent can ask you to sign in once in a new, empty browser window. Your own browser isn't touched. After you sign in, the session is checked against a page of that site, the temporary window and its folder are deleted, and only then is the signed-in session saved in the vault. Agents later use it without seeing it.

An agent can also fill a sign-in form in its own browser from a login you saved in the vault. It names the saved login and the fields; it never sees the password, and the vault asks for your approval.

### Choose background or foreground app use

By default, agents work in apps in the background, without bringing them to the front. Where an action needs the app in front (some shortcuts, or a picture of a covered window), the app comes forward briefly and your app comes back.

If you set `/computer_use/app_use` to `foreground`, agents bring apps to the front and type into them. CortexKit asks you to confirm this on your computer before it takes effect, unless you already approved that settings change. If you decline or don't answer, agents keep working in the background.

### Stop an agent

- **Stop the agent's turn** in the CortexKit apps. Every browser or app action still in progress is cancelled. An action that hadn't started is dropped; one that may already have had an effect is reported as unknown, and the agent reads again before retrying.
- **Touch the mouse or keyboard** to stop a takeover: once it sees your input it sends nothing further.
- **Take your Chrome tab back** with the extension's toolbar button, or drag it out of the **Agent** group.
- **Revoke an approval** in the CortexKit apps. Agents can also give up their own site approvals.

## Features

Platform availability:

| | Agent's own browser | Your Chrome | Desktop apps |
| --- | --- | --- | --- |
| macOS | Yes | Yes | Yes |
| Windows | Available in builds that record a completed review for the agent browser | Available in builds that record a completed review for personal Chrome tabs | Available in builds that record a completed review for Windows desktop apps |
| Linux (X11) | Yes | Built; enabled when its security review key is bound | Partly; see below |
| Linux (Wayland) | Yes | Built; enabled when its security review key is bound | Partly; see below |

Where the platforms differ:

- **Agent's own browser.** On supported builds, Automatic finds and verifies Google Chrome Stable when the agent needs it.
- **Saving a sign-in in the Credential Vault** works on macOS, and on Windows when the Windows agent browser is enabled. It isn't available on Linux.
- **Copying a sign-in from another browser on this computer** into the agent's browser works on macOS only, from Chrome, Chrome Canary, Brave, Edge, Chromium and Arc. Safari's sign-ins can't be copied. On Windows, Chrome protects saved sign-ins so only Chrome can read them.
- **Desktop apps on macOS** need the Accessibility, Screen Recording and Input Monitoring permissions for `ck-cerebellum`, granted in System Settings > Privacy & Security. macOS 27 renamed the Accessibility pane to Device Control and Data Access; the module's refusals use the name your macOS shows. Reading, pressing, writing into fields and typing work with the app in the background. A shortcut (with Command, Control or Option) sent to an app in the background needs a mouse-and-keyboard takeover approval, which brings the app forward briefly.
- **Calendar, Reminders, Contacts, Messages and Mail readers** work in official release builds once a release ships with the readers' completed security review, which the release build records; until then a release has neither the readers nor their two helpers. A build from source has them only when it carries that review record, and Settings can't turn them on. The two helpers, `ck-cerebellum-pim` and `ck-cerebellum-fda`, must sit beside `ck-cerebellum`. Calendar and Reminders need macOS 14 or later. For Messages and Mail, manually add the installed `ck-cerebellum-fda` to **Full Disk Access** in System Settings > Privacy & Security, only when your release includes it. Grant it only to that helper, not to `ck-cerebellum` or `ck-cerebellum-pim`.
- **Desktop apps on Linux (X11)** can be listed and opened, read, pressed, written into, waited on, and pictured one app window at a time. Typing and shortcuts work and can bring a background app forward; returning to the previous window is conditional. Mouse takeover can move, click, drag and scroll with your approval. Clicking, scrolling or pressing at a screen position, and pictures of the whole screen, aren't available.
- **Desktop apps on Linux (Wayland)** can read an app's contents, press, write into fields, list and open apps, and wait. Wayland doesn't let a program confirm where typed keys or pointer movements land, so typing, shortcuts and mouse takeover are refused, and pictures of windows aren't available.
- **The agent's cursor and preview**, which show where an agent is working, are shown on macOS only.
- **Locked screen.** On macOS and Linux, desktop actions are refused while the screen is locked. The agent's own browser keeps working.

## Security

### What it can reach

- **The agent's own browser profiles**, one per agent, kept apart from your own browsing.
- **Only the Chrome tabs you hand over**, plus tabs an agent opens in the **Agent** group. Other tabs are invisible to it. The extension connects to CortexKit through a channel only your account can open. Text reads mask some field values as a help, not a promise: a picture can still show them.
- **Only the apps and sites you approve**, apart from reading public pages and following ordinary links in the agent's own browser. It holds no passwords or other credentials of its own: signed-in sessions it captures go straight to the Credential Vault, and saved logins come from the vault only to be filled into the agent's own browser.

On Linux X11, desktop connections use only the filesystem socket `/tmp/.X11-unix/X<N>`, including the X RECORD connection used to check mouse delivery. Each new connection checks that the socket and server are the ones bound to the active logind session. An X server restart requires a fresh session check. A root-owned X server is refused, including when a setuid `Xorg.wrap` starts Xorg as root.

If logind leaves `Display` empty, the user manager may supply a display only if the socket peer is the distribution's package-owned Xorg (`/usr/lib/xorg/Xorg` or `/usr/libexec/Xorg`). This rules out nested servers such as Xephyr and Xvfb, but doesn't distinguish a second real Xorg with a dummy driver if the same user runs it in the same logind session. On kernels before Linux 6.5 that lack `SO_PEERPIDFD`, the peer's process start time is checked instead; a PID could still be reused between the initial socket credential read and opening its process directory.

When X11 typing brings an app forward, no new key down is committed after +950 ms from the front request. A committed down's write uses the 1 s I/O bound and can complete after the commit cutoff. These deadlines do not guarantee delivery or a maximum time holding the X server grab. If a later down is refused, earlier taps or modifiers may already have posted. Cleanup attempts matching releases and a checked ungrab; release or restore can remain unconfirmed, and the previous window may not be restored.

Cleanup releases are the one exception to the focus checks. When typing stops partway, cerebellum still tries to release every key the action may have pressed, even if another window now has the keyboard focus, because a key left held would be worse. A release doesn't type a character but can still reach that window, and it isn't always confirmed. A key whose press is known never to have been written is not released.

The switch back to the previous window is reported as restored only when one consistent reading of the X server, taken while it is briefly frozen, shows the previous window active and holding the keyboard focus. Otherwise cerebellum keeps watching for a short time and switches back later only on the same proof; the reply then says the switch back may still finish after it. The window manager can refuse, and the watch can end without switching. A program running as you that moves the keyboard focus directly, without the window manager, can be missed by these checks.

### What it stores, and where

Its data folder is `cortexkit/cerebellum` inside your data folder: `~/.local/share` on macOS and Linux, `%LOCALAPPDATA%` on Windows, or `XDG_DATA_HOME` when that is set. It holds:

- **Audit journals** for the browser, desktop apps and browser starts, and a record of recent refusals. Every action is written before it runs, so an interrupted action still leaves a record. The journals never store text that was typed, text from a page, or text read from the screen: text from an app is replaced by a placeholder and its length, and pictures of the screen are never written to them.
- **Your approvals** for sites, apps and the whole computer, and a list of sites the agent browsers have signed in to (the site names only, not the sessions).
- **The agent browser profiles**, which hold the agents' signed-in sessions. Backups leave these out; everything else above is included in backups.

Its settings live in `cortexkit/cerebellum.jsonc` inside your configuration folder: `~/.config` on macOS and Linux, `%APPDATA%` on Windows, or `XDG_CONFIG_HOME` when that is set.

**Sign-in captures** use a new, empty browser profile in a temporary folder, which is deleted before the signed-in session is saved in the vault. If the folder can't be deleted, nothing is saved. On macOS the folder is in the system's temporary folder, and before the browser starts it is confirmed to be excluded from Time Machine. On Windows it is under `%LOCALAPPDATA%\Temp\ck-cerebellum-capture`; it is left out of Windows' own backups but not out of other backup programs, for the few minutes it exists, and the approval card says so.

### What it asks you to approve

- **Each site**, by how far the agent may go there: reading pages, clicking ordinary links and buttons, filling in forms and other changes that can be undone, or making lasting changes. The agent's own browser and your Chrome are approved separately.
- **Sign-in and payment forms**, which always need an approval that names them. An approval for all sites never covers them.
- **Sites that aren't on the public internet**, such as addresses on your local network, which always need an approval for that exact site.
- **Each app**, for reading and acting inside it.
- **Each mouse takeover**: moving, clicking, dragging and scrolling your real pointer.
- **Bringing apps to the front** for foreground app use.
- **Filling in a saved login** from the vault, which the vault asks you to approve.

Automations run with nobody there to answer a card, so a flow can use only approvals you have already given that last; anything else is refused.

### What it always refuses

No approval allows these:

- **Key combinations that end or lock your session.**
  - macOS: Control-Command-Q, Shift-Command-Q, Option-Command-Esc, Shift-Command-Delete, and the same with Option and Shift added.
  - Windows: Windows+L, Ctrl+Alt+Delete, Ctrl+Alt+End and Windows+X, even with other modifier keys held.
  - Linux: Alt+SysRq combinations, Super+L, a Super key tap on its own, Ctrl+Alt+L, Ctrl+Alt+Delete, Ctrl+Alt+Backspace, Ctrl+Alt+F1 to F12, and the power, sleep, suspend, hibernate, log-off and screensaver keys.
- **Menu items that end or suspend your session or empty the Trash**, such as log out, restart, shut down, force quit, lock screen and sleep.
- **Typing into password and payment card fields** in a browser, and into password fields in an app. An agent asks you to enter those yourself, or hands you the sign-in page.
- **The CortexKit desktop app** on every platform, and iPhone Mirroring on macOS, because you confirm actions yourself there. No agent may read or act in them.
- **Pages that aren't web pages**, such as `file://` and `chrome://` addresses.

### Known limits

Other user accounts on the same computer can't reach the agent's browser, your handed-over Chrome tabs, or desktop control, on any platform.

Programs running under your own account are a different matter:

- **On macOS**, they are kept out of the agent's browser and out of Browser and Computer Use itself.
- **On Windows and Linux**, they can't be kept out. Any program running as you can read the sign-ins saved in the agent's browser, pretend to be the CortexKit Chrome extension, and interfere with what an agent is doing on screen. Browser and Computer Use makes this harder, but no program can fully protect itself from another program running in the same account. On Windows, such a program can also take over some background threads that Windows and its libraries start inside Chrome and inside Browser and Computer Use.

This includes an agent's own shell commands, which run as you. On Windows and Linux, treat anything an agent can run as able to reach the agent browser's sign-ins. The real protection is running agents in a sandbox, which CortexKit is building.

**App launches on Windows** check that the new process belongs to a Windows job (an operating-system group of processes), not that it belongs to Browser and Computer Use's own job. Under CortexKit's supervisor, the module's job forbids child processes from breaking away, so a newly launched app inherits that job.

**Packaged apps on Windows** (Settings, Calculator, Notepad, Terminal, Photos and other Store apps) can be read, pressed and filled in once the person opens them; `open_app` refuses them and asks the person to open the app. A packaged app is used only after Windows' own records show it is signed by the Microsoft Store or by Windows, isn't a developer-mode registration, and is healthy, and after its program and every folder above it are confirmed to sit in Windows' protected app folders where the person's programs can't change them. Otherwise it is refused with its reason: `package_not_store_signed`, `package_status_bad`, `package_external_location`, `package_files_writable`, or `package_files_unreadable` when Windows won't let Browser and Computer Use check the app's files. The approval names the app and its publisher; "Always allow" binds to the package, its app and its publisher. The lock screen, sign-in and account prompts (LockApp, the work or school account broker, CloudExperienceHost, the credential dialog, AccountsControl), Windows Security, Search and the touch keyboard host are refused like the Start menu and taskbar, with or without the person's approval.

**Mouse takeover on Linux (X11)** has two limits that come from X11 itself:

- If another program has grabbed the mouse, a click can reach that program instead of the app. This is usually reported as an unknown result, but not every case can be detected.
- Cerebellum tries to place a small window under the pointer so a button release can't land in the wrong window. If it can't, it still tries the release, without that window and without holding the display, so another program can redirect it. If it sees that the mouse it pressed with has changed, it doesn't send the release. In these cases a button can stay held, and the result is reported as unknown.

After an unknown result, the agent is told to read the screen again before it retries.

**Late focus restoration on Linux (X11):** A new call on either app can stop and wait for an earlier focus-restoration watch. A successful wait means the watch won't send any more requests. It doesn't mean the window manager has acted on a request already sent: X11's `SendEvent` acknowledgment comes from the X server, not the window manager.

**macOS readers** have two limits:

- `events.get` searches only within a capped time window around the date in the occurrence ID. If you move one instance of a repeating event outside that window, the lookup for that detached occurrence returns `ability_item_not_found`.
- Mailboxes with the same name in different Mail accounts are distinguished on the approval card only by an opaque account ID, not by the account name.

## Settings

You can change these settings in the Settings screen of the CortexKit desktop app, or in the settings file (see Security). They are your own settings; projects can't change them. App use and approval settings apply to the next call; the other settings apply when the module restarts.

### `/health/dispatch_heartbeat_stale_ms`

**Report a stuck action after.** How many milliseconds an action may go without progress before `ck health cerebellum` reports it as stuck. Default `2000` (2 seconds); from 1 to 86,400,000 (one day). Applies after a module restart. Changes only what health reports; it doesn't widen what agents can do.

### `/health/queue_age_stale_ms`

**Report a waiting action after.** How many milliseconds an action may wait in line before `ck health cerebellum` reports it as stuck. Default `30000` (30 seconds); from 1 to 86,400,000. Applies after a module restart. Changes only what health reports; it doesn't widen what agents can do.

### `/computer_use/agent_cursor`

**Show the agent's cursor.** Shows the agent's own cursor, with its name and picture, and a preview of where it is working while it acts in an app. Default `true`. The cursor is shown on macOS only. Applies after a module restart. It doesn't widen what agents can do.

### `/computer_use/app_use`

**How the agent uses apps.** `background` (the default) lets agents work in apps without bringing them to the front. `foreground` lets agents bring apps to the front and type into them, and asks you to confirm on your computer before it takes effect unless you already approved the settings change. Applies right away, at the agent's next app action. Setting it to `foreground` widens what agents can do.

### `/computer_use/app_approval`

**App approval.** With `each_app` (the default), each new app asks. With `signed_apps`, an attended agent can use an app signed by a developer team or the system without asking. The permission is listed for that agent and you can withdraw it. Unsigned and ad-hoc-signed apps still ask, and agents still can't use the Alfonso app, iPhone Mirroring or approval windows. Applies to the next call.

### `/computer_use/takeover_approval`

**Takeover approval.** Available only when the build includes support for timed approvals; other builds use `each_action`. With `each_action` (the default), takeover asks for each action. With `timed`, a takeover approval covers the agent's use of your mouse in the same running app for 30 minutes from approval. Using it does not extend it. The approval ends if the app exits, Cerebellum restarts, you return to `each_action`, or you withdraw it on the Permissions page. Takeover still stops when you move the mouse or press a key. Applies to the next call.

Withdrawing an approval stops every action that hasn't started posting input; an action already posting can finish.
An action starts posting when the dispatch worker begins its input sequence, after any wait for the fronting or input lock. That sequence may prepare the app before sending its first event.

### `/browser/mode`

**Agent browser.** Choose **Automatic** to find and verify Google Chrome Stable when an agent needs a browser, or **Off** to disable the agent's own browser. Changes apply after the module restarts. The default is Off: existing installations without an explicit mode become Off at the first restart after upgrade. New installations are set to Automatic by setup. Off doesn't affect tabs you hand over from your own Chrome.

### `/browser/website_approval`

**Website approval.** With `each_site` (the default), the website card leads with approvals for the requested site. With `all_sites`, permission for all public sites comes first when eligible. Sign-in and payment forms, local addresses, and lasting changes still need site-specific approval. Applies to the next call.

### `/user_browser/website_approval`

**Website approval in your Chrome tabs.** With `each_site` (the default), the card asks per site. With `all_sites`, it offers permission for all eligible public sites in Chrome tabs you hand over. The same exclusions apply as for the agent browser. Applies to the next call.

### `/approvals/device_check`

**Device check for approvals.** When `true`, approving website access, app access, or mouse and keyboard control requires verifying it's you on your device. If the approval service cannot require that check, the card is not sent. Default `false`. Saved sign-in approvals still require a check. Applies to the next call.

### `/browser/executable_path`

Hidden compatibility key. It is still validated in existing settings files but does not choose or enable the agent browser.

### `/browser/expected_identity`

Hidden compatibility key. It is still validated in existing settings files but does not determine which browser is trusted.

### `/browser/expected_identity/windows_publisher`

Hidden compatibility key in Windows builds that record a completed security review for the agent browser. It is retained for settings validation only.

### `/browser/launch_handshake_deadline_ms`

**Browser start time limit.** How many milliseconds the browser may take to start, including the system's first check of its signature. Default `10000` (10 seconds); from 1 to 30,000. Applies after a module restart. It doesn't widen what agents can do.

### `/browser/termination_grace_period_ms`

**Browser close time limit.** How many milliseconds the browser gets to close by itself before it is stopped. A shorter time can force it closed before it saves its profile. Default `5000` (5 seconds); from 1 to 5,000. Applies after a module restart. It doesn't widen what agents can do.

### `/browser/browser_idle_timeout_ms`

**Close an unused browser after.** How many milliseconds without agent activity before the agent's browser closes. Default `600000` (10 minutes); from 1 to 86,400,000. Applies after a module restart. A longer time keeps the browser and its sessions open longer, but it doesn't let agents do anything new.

### `/browser/browser_exit_observation_deadline_ms`

**Browser exit check time limit.** How many milliseconds to spend confirming the browser has exited after it is told to close, on top of the close time limit. Default `5000` (5 seconds); from 1 to 5,000. Applies after a module restart. It doesn't widen what agents can do.

### `/browser/navigation_settle_deadline_ms`

**Page load time limit.** How many milliseconds navigation, an action report or a read with `wait: "settle"` waits for page settlement. It must be longer than the 500-millisecond quiet period. Default `10000` (10 seconds); from 501 to 30,000. Applies after a module restart. It doesn't widen what agents can do.

## Commands

Browser and Computer Use adds no `ck` subcommand. Its programs have a few options of their own:

- `ck-cerebellum --version` prints the program's name, its version, and the source revision it was built from.
- `ck-cerebellum --manifest` prints what the module announces to CortexKit, without starting it.
- `ck-cerebellum-native-host --register` registers the connection between Chrome and CortexKit, which the Chrome extension needs. It ships only on platforms where "Your Chrome" is available. It prints nothing when it succeeds. On macOS and Linux it writes Chrome's native messaging file for `com.cortexkit.cerebellum` (on Linux, for both Google Chrome and Chromium); on Windows it writes that file under `%LOCALAPPDATA%\CortexKit\cerebellum` and registers it for Chrome under your user account.
- `ck-cerebellum-native-host --version` prints the native host's version.

## Troubleshooting

### `ck doctor`

On Windows builds that record a completed security review for the agent browser, `ck doctor` checks for leftover agent browser sessions regardless of mode. It checks installation permissions only when the user settings file says Automatic, even if an edit is still waiting for a restart. It doesn't start Chrome, report a missing installation, or edit settings. Possible findings:

- "Chrome is installed in a folder that programs running as you can change. The Chrome program file is checked, but other files it loads from that folder are not."
- "Couldn't check whether programs running as you can change your Chrome install."
- "The Chrome set for your agents is not the one installed for everyone on this computer. It doesn't get that install's protection against changes."
- "A Chrome window started for your agents may still be open. Close it, or restart Browser and Computer Use."
- "Couldn't tell whether a Chrome window started for your agents is still in use."

`ck doctor` also checks that its program is installed and that it runs healthy.

### `ck health cerebellum`

`ck health cerebellum` shows whether the module is healthy. It reports itself degraded when an action has gone without progress longer than `/health/dispatch_heartbeat_stale_ms`, when an action has waited in line or run longer than `/health/queue_age_stale_ms`, when work it gave up waiting for is still running, when it can't reach CortexKit's message bus, or when its settings were refused or haven't arrived; for settings, it suggests checking `ck config status`. It doesn't start or probe the browser.

When Cerebellum refuses to stage a catalog ability, the module's health report shows which rule the package failed and its byte position when known, rather than putting those details in the reply.

### Common refusals

- **A macOS permission is missing.** Desktop actions on macOS need Accessibility (called Device Control and Data Access from macOS 27), Screen Recording and Input Monitoring for `ck-cerebellum`. Grant the one named in System Settings > Privacy & Security, then restart the module: permissions are read only when it starts. If you already granted it, restart the module.
- **A Mail read failed.** The Mail reader needs its store files to be readable. Those files may not be readable while Mail is closed, so open Mail and try again.
- **The screen is locked.** On macOS and Linux, desktop actions are refused while the screen is locked. Unlock it and try again, or have the agent use the site's web version in its browser, which works while the screen is locked.
- **No usable desktop session on Linux.** Desktop actions need an active desktop session that can be checked; use one.
- **Typing, shortcuts or mouse takeover refused on Wayland.** Wayland doesn't allow them; the agent can still read, press and write into fields.
- **Windows isn't signed in.** On Windows, the agent's browser can't start unless CortexKit runs in a signed-in Windows session. Sign in to Windows on this computer, then start CortexKit from that session.
- **The agent's browser is off.** Choose **Automatic** under **Agent browser** and restart Browser and Computer Use. Until the restart, browser status and agent actions use the earlier mode.
- **Chrome not found or not verified.** Only Google Chrome Stable is supported. If only Beta or Unstable is installed, browser status is `not_installed` only when every Stable source was checked and confirmed absent. An unreadable Stable source gives `unverified` even if Beta or Unstable is present. `unsupported` means the build doesn't support the agent browser, not that Chrome is missing. Checking browser status does not start Chrome.
- **The extension isn't connected.** Load the CortexKit Chrome extension, run `ck-cerebellum-native-host --register`, and make sure Chrome is running.
- **The extension is out of date, or newer than the module.** Install the extension copy that came with your installed version, then click its reload button in `chrome://extensions`. If the extension is newer, you can update CortexKit instead.
- **A shortcut was refused for an app in the background.** Apps in the background don't reliably receive shortcut keys. The agent can use the equivalent button or menu item, or ask for a mouse-and-keyboard takeover.
- **An automation was refused.** A flow can't ask anyone for approval. Give the approval it needs beforehand, as a lasting approval for the agent that owns the flow.
