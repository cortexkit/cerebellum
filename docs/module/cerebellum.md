# Browser and Computer Use

Your Fonso, the AI partner you work with in Alfonso, can use a separate browser, Chrome tabs you hand over, and desktop apps. You decide which sites and apps it can use. Reading public pages in its own browser usually needs no approval. Some actions are always blocked.

## What it does

- **Gives each Fonso a browser of its own.** It starts your installed Chrome with a separate profile for each Fonso, so a sign-in you set up there stays there and never mixes with your own browsing. The Fonso can open pages, read them, take screenshots, scroll, click and type.
- **Works in your own Chrome when you ask it to.** With the Alfonso extension installed in Chrome, you hand a tab to a Fonso and take it back. The Fonso sees only the tabs you hand over and the tabs it opens itself.
- **Uses desktop apps.** It reads an app's window through the system's accessibility interface and acts on it: pressing buttons and menu items, writing into fields, typing, sending key shortcuts, opening apps and waiting for something to appear. Most of this happens without bringing the app to the front.
- **Takes over the mouse when you allow it.** For the few things that need the real pointer, a Fonso can move, click, drag and scroll where the platform supports it (see below). Once it sees you touch the mouse or keyboard, it sends nothing further.
- **Reads your calendar, reminders, contacts, messages and mail on macOS**, when you turn that on for a Fonso and choose what it may read. It can't change anything there.
- **Hands sign-ins to and from the Credential Vault.** You can sign in to a site in a fresh, empty browser window and have the signed-in session saved in the vault, and a Fonso can fill a sign-in form in its own browser from a login saved in the vault without ever seeing the password.
- **Keeps an audit journal** of every action, written before the action runs, without the text typed or shown on screen.

In both the Fonso's own browser and the Chrome tabs you hand over, a click, typing or a key press reports what changed in the page outline: `+` new, `~` changed and `-` gone. A new document gets a new outline. The report is limited to 4 KB and withholds credential and payment field values. If the page is still settling, the reply says so. A text snapshot shows an open modal dialog first, with its text and controls expanded.

Screenshots fit within 1568 pixels on their longest side and 1.15 megapixels. A pixel click uses the coordinates and dimensions of the image the tool delivered. To see more detail, the Fonso can capture a smaller region of a prior screenshot and click using that region image's own coordinates.

Other modules it works with:

- **Agent Coordination** is how Fonsos reach it: they get its two tools, one for the browser and one for desktop apps, through Agent Coordination.
- **Approvals** shows its approval cards, and you answer them there.
- **The vault** receives the signed-in sessions it captures and supplies the saved logins it fills in.
- **Chat Views** shows each browser and desktop action as a row in the conversation.
- **Agents and Projects** supplies each Fonso's name and picture, which it shows on the Fonso's cursor.
- **Automations** can run browser and app actions in a flow, within approvals you have already given, since nobody is there to answer a card.
- **Backup and Restore** includes journals and approvals, but excludes browser profiles because they hold signed-in sessions.

## How to use it

### Let a Fonso browse in its own browser

1. Install Google Chrome Stable if it isn't already installed. Setup has turned the Fonso's browser on. If you turned it off, choose **Automatic** under **Fonso browser** in Settings and restart Browser and Computer Use.
2. Ask your Fonso to do something on a site. When it needs your approval for that site, an approval card appears in the Alfonso apps.
3. Choose how long the approval lasts, or decline.

In its own browser, a Fonso can read public pages, click ordinary buttons and follow links without asking. When signed out, it can also type and edit ordinary fields on public sites. This access is independent of any site permission. It does not apply to tabs in your Chrome.

Actions the browser recognizes as lasting changes, sign-in or payment submissions, and access to private sites need approval. A site can save changes automatically after a click or edit.

The Fonso's browser closes automatically after a period of inactivity (see `/browser/browser_idle_timeout_ms`).

### Hand a tab in your own Chrome to a Fonso

1. Install the Alfonso extension in Chrome (below).
2. In Chrome, click the extension's toolbar button, **Hand this tab to a Fonso / take it back**, or right-click the page and choose **Hand tab to a Fonso / take it back**. The tab stays in its window and joins that window's blue tab group named **Fonso**. You can also drag a tab into such a group.
3. If an existing approval does not cover the site and action, the Fonso asks for permission. Approving a site in your Chrome does not approve it in the Fonso's own browser, or vice versa.

Chrome shows a debugging bar while the Fonso acts. To take a tab back, click the toolbar button again or drag the tab out of the **Fonso** group. Tabs outside these groups are invisible to the Fonso.

You can also ask the Fonso to return one tab you handed over and keep working in the others. The tab stays open in Chrome. Returning it doesn't change your site permissions.

If you click or type in a shared tab, your Fonso must read the page again before acting.

### Install the Alfonso extension

The Alfonso extension works with Google Chrome only, on the platforms where "Your Chrome" is available (see the platform table below). It isn't in the Chrome Web Store yet, so you load it from a folder on your computer. Setup has already put it there: `cerebellum-extension` in CortexKit's data folder, which is `~/.local/share/cortexkit` on macOS.

1. Open `chrome://extensions` in Chrome.
2. Turn on **Developer mode**, click **Load unpacked**, and choose the folder `~/.local/share/cortexkit/cerebellum-extension`. In the macOS file dialog, press Command-Shift-G to type the path, because the folder is hidden. Chrome lists the extension as **Alfonso**.
3. If you installed Chrome after CortexKit, register the connection between the two once: run `~/.local/share/cortexkit/bin/ck-cerebellum-native-host --register` in a terminal.

After an update of Browser and Computer Use, click the extension's reload button on the same page.

If you didn't install with `ck setup`, unzip `ck-cerebellum-extension-<platform>.zip` from the release into a folder you will keep, choose that folder in step 2, and always do step 3.

Chrome 137 and later ignores the `--load-extension` command-line switch, so don't use it to install the extension.

### Approve a site or an app

Approval cards appear in the Alfonso apps. A site card names the access level. The levels are the same in both browsers, but approvals for the Fonso's browser and your Chrome are separate.

- **Browse:** Read pages, follow links and click ordinary buttons.
- **Edit:** Also type and change form fields.
- **Full site access:** Also make lasting changes, such as saving, sending and posting. This includes submitting sign-in and payment forms and forms the browser couldn't check for sensitive fields. The Fonso still can't type directly into password or payment fields.

A site can save changes when the Fonso clicks or types. These limits apply to the Fonso's actions, not to how the site responds.

With **Ask by level**, the card asks for the level the action needs. If a later action needs more access, the Fonso asks again. With **Full site access**, the card offers all three levels on the named sites, even for a read that needs approval. Check the sites and level under each choice:

- **Up to 30 minutes** covers only the exact sites named on the card. The clock starts when Approvals accepts your answer on the requesting computer. Time asleep counts. Using the permission or changing the clock doesn't extend it. Restarting Browser and Computer Use ends temporary access, but restarting Chrome alone doesn't.
- **Always** survives both restarts. The card says whether it covers only the exact site or the domain and its subdomains. Domain access applies only over HTTPS on port 443.
- **Eligible public sites**, under **Danger zone** when offered, covers Browse or Edit, never Full site access.
- **Don't allow** refuses the request. An unanswered card also expires without granting access.

If the computer's clock moves back and Approvals can't establish which answer came last, Browser and Computer Use leaves the existing permission unchanged. You can still withdraw it in Permissions.

An app card asks to **Allow access to** the app, for reading and acting inside it. Depending on who is asking, it offers **Use** the app **for 30 minutes** or **Allow this call once**, **Always allow** the app, the whole computer for 30 minutes or always (marked as risky), and **Don't allow**. If an app's code signature changes after you approved it, the card says so.

### Approve a mouse takeover

Moving, clicking, dragging and scrolling with your real pointer need the **Allow mouse and keyboard control** card. **Allow this takeover once** covers that one action only; the next one asks again. Each pointer action is checked on its own even under a longer approval, so an approval never lets an action repeat by itself.

Once a takeover sees you touch the mouse or keyboard, it sends nothing further, and nothing is sent if you used them in the last second. It then tries to release any button it was holding; on Linux X11 that release can fail (see below), and the result is reported as unknown.

### Hand a sign-in to your Fonso

When a Fonso reaches a sign-in page in its own browser, it can hand the window to you. The browser comes to the front, you sign in, and the Fonso takes the page back when it sees the sign-in finish, when the Fonso resumes, or after 10 minutes. While you have the window, the Fonso can't act in that browser.

To save a sign-in in the Credential Vault, a Fonso can ask you to sign in once in a new, empty browser window. Your own browser isn't touched. After you sign in, the session is checked against a page of that site, the temporary window and its folder are deleted, and only then is the signed-in session saved in the vault. Fonsos later use it without seeing it.

A Fonso can also fill a sign-in form in its own browser from a login you saved in the vault. It names the saved login and the fields; it never sees the password, and the vault asks for your approval.

### Let a Fonso read your calendar, reminders, contacts, messages or mail

This works on macOS. Each of the five is an ability that you turn on for one Fonso at a time.

1. In the Alfonso desktop app, right-click the Fonso in the list on the left and choose **Details…**. In the row **Made of**, press **Change…** and open the tab **Abilities**.
2. Tick the box beside the ability, for example Calendar, and choose below it what the Fonso may read: single calendars, reminder lists, contact groups or mailboxes. For Messages, choose all chats or the phone numbers and addresses you list.
3. Press **Save** and confirm that it's you.
4. macOS asks for its own permission the first time. Calendar, Reminders and Contacts each ask once. Messages and Mail need **Full Disk Access** for the small helper program `ck-cerebellum-fda`; the app shows you where to turn it on.

You can also just ask your Fonso for something in your calendar. It then sends you an approval card for the ability.

A Fonso sees only what you chose. If you listed single people in Messages, it sees a group chat only when you listed everyone in it. It can read, but not send, change or delete. What it reads goes to the AI model it works with, like everything else it reads.

To stop it, untick the ability on the same page and save, or press **Revoke** beside it in the list **Permissions** on the page **Computers**.

### Choose background or foreground app use

By default, Fonsos work in apps in the background, without bringing them to the front. Where an action needs the app in front (some shortcuts, or a picture of a covered window), the app comes forward briefly and your app comes back. On macOS this includes many menu commands: you may see the app's menu open for a moment before the command runs.

If you set `/computer_use/app_use` to `foreground`, Fonsos bring apps to the front and type into them. CortexKit asks you to confirm the change unless you already approved it in Settings. If you decline or don't answer, Fonsos keep working in the background.

### Stop a Fonso

- **Stop the Fonso's turn** in the Alfonso apps. Every browser or app action still in progress is cancelled. An action that hadn't started is dropped; one that may already have had an effect is reported as unknown, and the Fonso reads again before retrying. When typing or key presses in a background app on macOS stop cleanly, the Fonso is also told how many key events were sent and whether a key may still be held.
- **Touch the mouse or keyboard** to stop a takeover: once it sees your input it sends nothing further.
- **Take your Chrome tab back** with the extension's toolbar button, or drag it out of the **Fonso** group.
- **Revoke an approval** in the Alfonso apps. Fonsos can also give up their own site approvals.

## Features

Platform availability:

| | Fonso's own browser | Your Chrome | Desktop apps |
| --- | --- | --- | --- |
| macOS | Yes | Yes | Yes |
| Windows | Available in builds that record a completed review for the Fonso browser | Available in builds that record a completed review for personal Chrome tabs | Available in builds that record a completed review for Windows desktop apps |
| Linux (X11) | Yes | Built; enabled when its security review key is bound | Partly; see below |
| Linux (Wayland) | Yes | Built; enabled when its security review key is bound | Partly; see below |

Where the platforms differ:

- **Fonso's own browser.** On supported builds, Automatic finds and verifies Google Chrome Stable when the Fonso needs it.
- **Saving a sign-in in the Credential Vault** works on macOS, and on Windows when the Windows Fonso browser is enabled. It isn't available on Linux.
- **Copying a sign-in from another browser on this computer** into the Fonso's browser works on macOS only, from Chrome, Chrome Canary, Brave, Edge, Chromium and Arc. Safari's sign-ins can't be copied. On Windows, Chrome protects saved sign-ins so only Chrome can read them.
- **Desktop apps on macOS** need the Accessibility, Screen Recording and Input Monitoring permissions for `ck-cerebellum`, granted in System Settings > Privacy & Security. macOS 27 renamed the Accessibility pane to Device Control and Data Access; the module's refusals use the name your macOS shows. Reading, pressing, writing into fields and typing work with the app in the background. A shortcut (with Command, Control or Option) sent to an app in the background needs a mouse-and-keyboard takeover approval, which brings the app forward briefly.
- **Reading Calendar, Reminders, Contacts, Messages and Mail** works on macOS only; Calendar and Reminders need macOS 14 or later. Two small helper programs do the reading, `ck-cerebellum-pim` for the first three and `ck-cerebellum-fda` for Messages and Mail. They must sit beside `ck-cerebellum`, where the installer puts them. Give **Full Disk Access** (System Settings > Privacy & Security) only to `ck-cerebellum-fda`, not to `ck-cerebellum` or `ck-cerebellum-pim`. If you build from source, the readers stay off: only a release that passed their security review contains them.
- **Desktop apps on Linux (X11)** can be listed and opened, read, pressed, written into, waited on, and pictured one app window at a time. Typing and shortcuts work and can bring a background app forward; returning to the previous window is conditional. Mouse takeover can move, click, drag and scroll with your approval. Clicking, scrolling or pressing at a screen position, and pictures of the whole screen, aren't available.
- **Desktop apps on Linux (Wayland)** can read an app's contents, press, write into fields, list and open apps, and wait. Wayland doesn't let a program confirm where typed keys or pointer movements land, so typing, shortcuts and mouse takeover are refused, and pictures of windows aren't available.
- **The Fonso's cursor and preview**, which show where a Fonso is working, are shown on macOS only.
- **Locked screen.** Desktop actions are refused while the screen is locked, and an action that is running when you lock it stops. The Fonso's own browser keeps working. On Linux, this works with the desktop's own screen lock: GNOME, Plasma and others that report the lock to the system. Simple lockers such as i3lock or slock usually don't report it, so a Fonso can still read apps, press buttons and write into fields while one of them is showing.

## Security

### What it can reach

- **Separate browser profiles**, one per Fonso, kept apart from your own browsing.
- **Only the Chrome tabs you hand over**, plus tabs a Fonso opens in the **Fonso** group. Other tabs are invisible to it. The extension connects to CortexKit through a channel only your account can open. Text reads mask some field values as a help, not a promise: a picture can still show them.
- **Site and app permissions** for each Fonso, separate from ordinary public browsing in its own browser. Captured sign-ins go straight to the Credential Vault. Saved logins can be filled only in the Fonso's own browser.

On Linux X11, desktop connections use only the filesystem socket `/tmp/.X11-unix/X<N>`, including the X RECORD connection used to check mouse delivery. Each new connection checks that the socket and server are the ones bound to the active logind session. An X server restart requires a fresh session check. A root-owned X server is refused, including when a setuid `Xorg.wrap` starts Xorg as root.

If logind leaves `Display` empty, the user manager may supply a display only if the socket peer is the distribution's package-owned Xorg (`/usr/lib/xorg/Xorg` or `/usr/libexec/Xorg`). This rules out nested servers such as Xephyr and Xvfb, but doesn't distinguish a second real Xorg with a dummy driver if the same user runs it in the same logind session. On kernels before Linux 6.5 that lack `SO_PEERPIDFD`, the peer's process start time is checked instead; a PID could still be reused between the initial socket credential read and opening its process directory.

When X11 typing brings an app forward, no new key down is committed after +950 ms from the front request. A committed down's write uses the 1 s I/O bound and can complete after the commit cutoff. These deadlines do not guarantee delivery or a maximum time holding the X server grab. If a later down is refused, earlier taps or modifiers may already have posted. Cleanup attempts matching releases and a checked ungrab; release or restore can remain unconfirmed, and the previous window may not be restored.

Cleanup releases are the one exception to the focus checks. When typing stops partway, cerebellum still tries to release every key the action may have pressed, even if another window now has the keyboard focus, because a key left held would be worse. A release doesn't type a character but can still reach that window, and it isn't always confirmed. A key whose press is known never to have been written is not released.

The switch back to the previous window is reported as restored only when one consistent reading of the X server, taken while it is briefly frozen, shows the previous window active and holding the keyboard focus. Otherwise cerebellum keeps watching for a short time and switches back later only on the same proof; the reply then says the switch back may still finish after it. The window manager can refuse, and the watch can end without switching. A program running as you that moves the keyboard focus directly, without the window manager, can be missed by these checks.

### What it stores, and where

Its data folder is `cortexkit/cerebellum` inside your data folder: `~/.local/share` on macOS and Linux, `%LOCALAPPDATA%` on Windows, or `XDG_DATA_HOME` when that is set. It holds:

- **Audit journals** for the browser, desktop apps and browser starts, and a record of recent refusals. Every action is written before it runs, so an interrupted action still leaves a record. The journals never store text that was typed, text from a page, or text read from the screen: text from an app is replaced by a placeholder and its length, and pictures of the screen are never written to them.
- **Your approvals** for sites, apps, abilities and the whole computer, and a list of sites your Fonsos have signed in to in their own browsers (site names only, not sessions). For an ability, this includes what you chose, such as a calendar's internal number or a phone number in Messages.
- **Which Fonsos read private content, and when**, without the content. Other parts of CortexKit use this to protect it.
- **Which emails your Fonsos answered** at the address you gave them, so that the card for a second answer can say so. Each entry is a time and a code that can't be turned back into the email: no address, subject or text. At most 5,000 entries are kept.
- **Approval cards you haven't answered yet**, with the site or app each one is about.
- **Installed abilities**, and working records without any content: which calls were answered (48 hours), rows waiting to be shown in the conversation (at most a day; each names the action, and the site or app), and how long apps took to start and to return to the front.
- **Fonsos that moved** to or from another computer: the steps of the move, and which Fonsos have left this computer.
- **Browser profiles** for your Fonsos, including signed-in sessions.

CortexKit's backups include the audit journals, your approvals, the list of sites your Fonsos have signed in to, unanswered cards, the notes about private content, the list of answered emails, the records of answered calls and of moves, and how long apps took to start. They leave out browser profiles, installed abilities, the rows waiting to be shown, and how long apps took to return to the front.

Its settings live in `cortexkit/cerebellum.jsonc` inside your configuration folder: `~/.config` on macOS and Linux, `%APPDATA%` on Windows, or `XDG_CONFIG_HOME` when that is set.

**Sign-in captures** use a new, empty browser profile in a temporary folder, which is deleted before the signed-in session is saved in the vault. If the folder can't be deleted, nothing is saved. On macOS the folder is in the system's temporary folder, and before the browser starts it is confirmed to be excluded from Time Machine. On Windows it is under `%LOCALAPPDATA%\Temp\ck-cerebellum-capture`; it is left out of Windows' own backups but not out of other backup programs, for the few minutes it exists, and the approval card says so.

### What it asks you to approve

- **Each site**, at the Browse, Edit or Full site access level shown on the card. The Fonso's own browser and your Chrome are approved separately.
- **Submitting sign-in, payment or unchecked forms**, which requires Full site access for that site. An approval for all sites never covers those submissions.
- **Sites that aren't on the public internet**, such as addresses on your local network, which always need an approval for that exact site.
- **Each app**, for reading and acting inside it.
- **Each ability**, for one Fonso and what you chose for it, such as two calendars.
- **Each mouse takeover**: moving, clicking, dragging and scrolling your real pointer.
- **Bringing apps to the front** for foreground app use.
- **Filling in a saved login** from the vault, which the vault asks you to approve.

Automations run with nobody there to answer a card, so a flow can use only approvals you have already given that last; anything else is refused.

### What it always refuses

No approval allows these:

- **Key combinations that end or lock your session.**
  - macOS: Control-Command-Q, Shift-Command-Q, Option-Command-Esc, Shift-Command-Delete, and the same with Option and Shift added. Also Control-F2 and Control-F8, with any other modifier keys, because they put the keyboard into the menus. What counts is what a key types, not where it is. This is checked in every keyboard layout in your input menu. If you use an input method such as Pinyin, its layouts are checked too.
  - macOS, shortcuts that could turn into another one: macOS can switch the keyboard layout by itself when an app comes to the front. While that is turned on, a shortcut is refused if its key means a different shortcut in another of these layouts. If a layout can't be read, every shortcut with a letter, a number or a sign is refused.
  - macOS, shortcuts you gave to a command in the Apple menu, such as Sleep. If an app doesn't make its Apple menu readable in time, this can't be checked, and the shortcut is sent.
  - Windows: Windows+L, Ctrl+Alt+Delete, Ctrl+Alt+End and Windows+X, even with other modifier keys held.
  - Linux: Alt+SysRq combinations, Super+L, a Super key tap on its own, Ctrl+Alt+L, Ctrl+Alt+Delete, Ctrl+Alt+Backspace, Ctrl+Alt+F1 to F12, and the power, sleep, suspend, hibernate, log-off and screensaver keys.
- **Menu items that end or suspend your session or empty the Trash**, such as log out, restart, shut down, force quit, lock screen and sleep. On macOS that covers the whole Apple menu in every app, and any menu item whose keyboard shortcut is one of the refused key combinations, in any language. While an app on macOS shows an open menu, a Fonso can't send it any key except Esc, because arrow keys and Return would reach those items too.
- **Typing into password and payment card fields** in a browser, and into password fields in an app (on macOS with one limit, see [Known limits](#known-limits)). A Fonso asks you to enter those yourself, or hands you the sign-in page.
- **The Alfonso desktop app** on every platform, and iPhone Mirroring on macOS, because you confirm actions yourself there. Neither Fonsos nor their workers may read or act in them.
- **Pages that aren't web pages**, such as `file://` and `chrome://` addresses.

### Known limits

Other user accounts on the same computer can't reach a Fonso's own browser, your handed-over Chrome tabs, or desktop control, on any platform.

Programs running under your own account are a different matter:

- **On macOS**, they are kept out of the Fonso's own browser and out of Browser and Computer Use itself.
- **On Windows and Linux**, they can't be kept out. Any program running as you can read the sign-ins saved in a Fonso's own browser, pretend to be the Alfonso extension, and interfere with what a Fonso is doing on screen. Browser and Computer Use makes this harder, but no program can fully protect itself from another program running in the same account. On Windows, such a program can also take over some background threads that Windows and its libraries start inside Chrome and inside Browser and Computer Use.

This includes a Fonso's own shell commands, which run as you. On Windows and Linux, treat anything a Fonso can run as able to reach the sign-ins in its own browser. The real protection is running those commands in a sandbox, which CortexKit is building.

**App launches on Windows** check that the new process belongs to a Windows job (an operating-system group of processes), not that it belongs to Browser and Computer Use's own job. Under CortexKit's supervisor, the module's job forbids child processes from breaking away, so a newly launched app inherits that job.

**Packaged apps on Windows.** Desktop control is not enabled in release builds yet. In builds that enable it, a Fonso can read, press and fill in Settings, Calculator, Notepad, Terminal and Photos after the person opens them. `open_app` cannot launch packaged apps.

Browser and Computer Use checks the current user's Windows registration. It requires a Store or System signature, a healthy package and a non-development registration. It rejects declared external locations and mutable installation folders. The program must also have been started from inside the registered install folder. That is decided on the names the Windows kernel records, because a program running as the person can redirect a drive letter such as `C:`. A program started by a short (8.3) name or in another letter case is refused, and the same check runs again just before an action. These checks do not determine how the person obtained the package or where it stores personal files.

Refusals include `package_not_store_signed`, `package_status_bad`, `package_external_location` (also for a program outside the registered install folder) and `package_files_writable` (a declared mutable folder, as in some Store games). Before each action, the package, application and publisher must still match the approval. A Store update that preserves that identity does not require a new approval.

Protected targets include the Start menu, taskbar, lock screen, sign-in and account prompts (LockApp, the work or school account broker, CloudExperienceHost, the credential dialog and AccountsControl), Windows Hello enrollment, SmartScreen's app-reputation prompt, family safety controls, the assigned-access lock screen, Take a Test, Windows Security on Windows 10 and 11, Search and the touch keyboard host. Approval does not override these exclusions.

**Password fields in apps on macOS.** A Fonso looks at the field before it types, and again after every Tab and new line in its text, and stops at a password field. It waits half a second for the app to move there. If the app takes longer, or moves to a password field by itself while ordinary letters are typed, the rest of the Fonso's text can land in that field. The Fonso still can't read what's in it.

**A power cut on Windows.** Windows doesn't confirm that a new folder has reached the disk. If the power fails within seconds of your very first approval, that approval can be gone afterwards, and you're asked again.

**Keyboard and mouse input on Windows.** If another program intercepts a key press or mouse action first, Browser and Computer Use may not see it. That input cannot be relied on to stop a Fonso’s action.

**Mouse takeover on Linux (X11)** has two limits that come from X11 itself:

- If another program has grabbed the mouse, a click can reach that program instead of the app. This is usually reported as an unknown result, but not every case can be detected.
- Cerebellum tries to place a small window under the pointer so a button release can't land in the wrong window. If it can't, it still tries the release, without that window and without holding the display, so another program can redirect it. If it sees that the mouse it pressed with has changed, it doesn't send the release. In these cases a button can stay held, and the result is reported as unknown.

After an unknown result, the Fonso is told to read the screen again before it retries.

**Late focus restoration on Linux (X11):** A new call on either app can stop and wait for an earlier focus-restoration watch. A successful wait means the watch won't send any more requests. It doesn't mean the window manager has acted on a request already sent: X11's `SendEvent` acknowledgment comes from the X server, not the window manager.

**macOS readers** have two limits:

- `events.get` searches only within a capped time window around the date in the occurrence ID. If you move one instance of a repeating event outside that window, the lookup for that detached occurrence returns `ability_item_not_found`.
- Mailboxes with the same name in different Mail accounts are distinguished on the approval card only by an opaque account ID, not by the account name.

## Settings

You can change these settings in the Settings screen of the Alfonso desktop app, or in the settings file (see Security). They are your own settings; projects can't change them. App use and approval settings apply to the next call, and the notice about macOS's permission windows changes right away; the other settings apply when the module restarts.

### `/health/dispatch_heartbeat_stale_ms`

Hidden former setting. `ck health cerebellum` reports an action as stuck after 2 seconds without progress; this is no longer adjustable. Existing settings files that still set this key load without an error, and its value is ignored, but it must stay a whole number from 1 to 86,400,000.

### `/health/queue_age_stale_ms`

Hidden former setting. `ck health cerebellum` reports an action as stuck after it waits in line for 30 seconds; this is no longer adjustable. Existing settings files that still set this key load without an error, and its value is ignored, but it must stay a whole number from 1 to 86,400,000.

### `/computer_use/agent_cursor`

**Show the Fonso's cursor.** Shows the Fonso's own cursor, with its name and picture, and a preview of where it is working while it acts in an app. Default `true`. The cursor is shown on macOS only. Applies after a module restart. It doesn't widen what Fonsos can do.

### `/computer_use/app_use`

**How apps are used.** `background` (the default) lets Fonsos work in apps without bringing them to the front. `foreground` lets Fonsos bring apps to the front and type into them. You must confirm this wider access unless you already approved the change in Settings. The setting applies to the next app action.

### `/computer_use/app_approval`

**App approval.** With `each_app` (the default), each new app asks. The card names the app and, on lines of their own, its publisher and its identifier. The app chooses its name, but not those lines. An unknown publisher is shown as unknown. With `signed_apps`, an attended Fonso can use an app signed by a developer team or the system without asking. The permission is listed for that Fonso and you can withdraw it. Unsigned and ad-hoc-signed apps still ask, and Fonsos still can't use the Alfonso app, iPhone Mirroring or approval windows. Applies to the next call.

### `/computer_use/takeover_approval`

**Takeover approval.** Available only when the build includes support for timed approvals; other builds use `each_action`. With `each_action` (the default), takeover asks for each action. With `timed`, a takeover approval covers the Fonso's use of your mouse in the same running app for 30 minutes from approval. Using it does not extend it. The approval ends if the app exits, Cerebellum restarts, you return to `each_action`, or you withdraw it on the Permissions page. Takeover still stops when you move the mouse or press a key. Applies to the next call.

Withdrawing an approval stops every action that hasn't started posting input; an action already posting can finish.
An action starts posting when the dispatch worker begins its input sequence, after any wait for the fronting or input lock. That sequence may prepare the app before sending its first event.

### `/computer_use/permission_notices`

**Tell you when your Mac asks for a permission.** macOS asks in a window whether a program may, for example, read your Downloads folder. The program waits until somebody answers. When such a window has been open for 20 seconds and nobody is using the Mac, your phone gets a notice with macOS's question. You still answer at the Mac; nothing is clicked for you. The notice goes away once the window is closed. Default `true`. Only macOS shows such windows, so the setting exists only there. Applies right away.

### `/browser/mode`

**Fonso browser.** Choose **Automatic** to find and verify Google Chrome Stable when a Fonso needs a browser, or **Off** to disable the Fonso browser. Changes apply after the module restarts. The default is Off: existing installations without an explicit mode become Off at the first restart after upgrade. New installations are set to Automatic by setup. Off doesn't affect tabs you hand over from your own Chrome.

### `/browser/website_approval`

**Website approval.** With `each_site` (the default), the website card leads with approvals for the requested site. With `all_sites`, permission for all public sites comes first when eligible. Sign-in and payment forms, local addresses, and lasting changes still need site-specific approval. Applies to the next call.

### `/user_browser/website_approval`

**Website approval in your Chrome tabs.** With `each_site` (the default), the card asks per site. With `all_sites`, it offers permission for all eligible public sites in Chrome tabs you hand over. The same exclusions apply as for the Fonso's own browser. Applies to the next call.

### `/approvals/website_access`

**Website access per approval.** **Ask by level** (`by_level`, the default) offers Browse, Edit or Full site access as needed. **Full site access** (`full_site`) offers one approval for all three levels on named sites. Changing this setting doesn't grant access or change open cards or existing approvals. See [settings](../settings.md#approvalswebsite_access) for preset behavior.

### `/approvals/device_check`

**Verify it's you for approvals.** When `true`, approving website access, app access, or mouse and keyboard control asks you to verify it's you on your device. If the approval service cannot ask for that, the approval card is not shown. Default `false`. Saved sign-in approvals always ask you to verify it's you. Applies to the next call.

### `/browser/executable_path`

Hidden compatibility key. It is still validated in existing settings files but does not choose or enable the Fonso browser.

### `/browser/expected_identity`

Hidden compatibility key. It is still validated in existing settings files but does not determine which browser is trusted.

### `/browser/expected_identity/windows_publisher`

Hidden compatibility key in Windows builds that record a completed security review for the Fonso browser. It is retained for settings validation only.

### `/browser/launch_handshake_deadline_ms`

Hidden former setting. The browser may take 20 seconds to start, including the system's first check of its signature; this is no longer adjustable. Existing settings files that still set this key load without an error, and its value is ignored, but it must stay a whole number from 1 to 30,000.

### `/browser/termination_grace_period_ms`

Hidden former setting. The browser gets 5 seconds to close by itself before it is stopped; this is no longer adjustable. Existing settings files that still set this key load without an error, and its value is ignored, but it must stay a whole number from 1 to 5,000.

### `/browser/browser_idle_timeout_minutes`

**Close an unused browser after.** How many minutes the Fonso's own browser may go unused before it closes. Default `10`; from 1 to 1,440 (one day). Applies after a module restart. A longer time keeps the browser and its sessions open longer, but it doesn't let Fonsos do anything new.

### `/browser/browser_idle_timeout_ms`

Hidden former form of `/browser/browser_idle_timeout_minutes`, in milliseconds. A settings file that sets only this key keeps working: the value is rounded up to whole minutes. When both keys are set, the minutes win. It must stay a whole number from 1 to 86,400,000.

### `/browser/browser_exit_observation_deadline_ms`

Hidden former setting. Confirming the browser has exited after it is told to close takes up to 5 seconds, on top of the close time limit; this is no longer adjustable. Existing settings files that still set this key load without an error, and its value is ignored, but it must stay a whole number from 1 to 5,000.

### `/browser/navigation_settle_deadline_ms`

Hidden former setting. Navigation, an action report or a read with `wait: "settle"` waits up to 10 seconds for page settlement; this is no longer adjustable. Existing settings files that still set this key load without an error, and its value is ignored, but it must stay a whole number from 501 to 30,000.

## Commands

Browser and Computer Use adds no `ck` subcommand. Its programs have a few options of their own:

- `ck-cerebellum --version` prints the program's name, its version, and the source revision it was built from.
- `ck-cerebellum --manifest` prints what the module announces to CortexKit, without starting it.
- `ck-cerebellum-native-host --register` registers the connection between Chrome and CortexKit, which the Alfonso extension needs. It ships only on platforms where "Your Chrome" is available. It prints nothing when it succeeds. On macOS and Linux it writes Chrome's native messaging file for `com.cortexkit.cerebellum` (on Linux, for both Google Chrome and Chromium); on Windows it writes that file under `%LOCALAPPDATA%\CortexKit\cerebellum` and registers it for Chrome under your user account.
- `ck-cerebellum-native-host --version` prints the native host's version.

## Troubleshooting

### `ck doctor`

On Windows builds that record a completed security review for the Fonso browser, `ck doctor` checks for leftover Fonso browser sessions regardless of mode. It checks installation permissions only when the user settings file says Automatic, even if an edit is still waiting for a restart. It doesn't start Chrome, report a missing installation, or edit settings. Possible findings:

- "Chrome is installed in a folder that programs running as you can change. The Chrome program file is checked, but other files it loads from that folder are not."
- "Couldn't check whether programs running as you can change your Chrome install."
- "The Chrome set for your Fonsos is not the one installed for everyone on this computer. It doesn't get that install's protection against changes."
- "A Chrome window started for your Fonsos may still be open. Close it, or restart Browser and Computer Use."
- "Couldn't tell whether a Chrome window started for your Fonsos is still in use."

On macOS and Linux, `ck doctor` and `ck health cerebellum` tell you for seven days when Browser and Computer Use started and found that other accounts on this computer could change your saved permissions, for example after a backup was restored. It closes the folder or file at that start and keeps your permissions. Look through them, because another account may have changed them.

`ck doctor` also checks that its program is installed and that it runs healthy.

### `ck health cerebellum`

`ck health cerebellum` shows whether the module is healthy. It reports itself degraded when an action has gone without progress longer than `/health/dispatch_heartbeat_stale_ms`, when an action has waited in line or run longer than `/health/queue_age_stale_ms`, when work it gave up waiting for is still running, when it can't reach CortexKit's message bus, or when its settings were refused or haven't arrived; for settings, it suggests checking `ck config status`. It doesn't start or probe the browser.

When Cerebellum refuses to stage a catalog ability, the module's health report shows which rule the package failed and its byte position when known, rather than putting those details in the reply.

### Common refusals

- **A macOS permission is missing.** Desktop actions on macOS need Accessibility (called Device Control and Data Access from macOS 27), Screen Recording and Input Monitoring for `ck-cerebellum`. Grant the one named in System Settings > Privacy & Security, then restart the module: permissions are read only when it starts. If you already granted it, restart the module.
- **A Mail read failed.** The Mail reader needs its store files to be readable. Those files may not be readable while Mail is closed, so open Mail and try again.
- **The screen is locked.** Desktop actions are refused while the screen is locked. Unlock it and try again, or have the Fonso use the site's web version in its own browser, which works while the screen is locked. On Linux, only the desktop's own screen lock is recognised, not simple lockers such as i3lock or slock.
- **No usable desktop session on Linux.** Desktop actions need an active desktop session that can be checked; use one.
- **Typing, shortcuts or mouse takeover refused on Wayland.** Wayland doesn't allow them; the Fonso can still read, press and write into fields.
- **Windows isn't signed in.** On Windows, the Fonso's browser can't start unless CortexKit runs in a signed-in Windows session. Sign in to Windows on this computer, then start CortexKit from that session.
- **The Fonso's browser is off.** Choose **Automatic** under **Fonso browser** and restart Browser and Computer Use. Until the restart, browser status and Fonso actions use the earlier mode.
- **Chrome not found or not verified.** Only Google Chrome Stable is supported. If only Beta or Unstable is installed, browser status is `not_installed` only when every Stable source was checked and confirmed absent. An unreadable Stable source gives `unverified` even if Beta or Unstable is present. `unsupported` means the build doesn't support the Fonso browser, not that Chrome is missing. Checking browser status does not start Chrome.
- **The extension isn't connected.** Load the Alfonso extension in Chrome, run `ck-cerebellum-native-host --register`, and make sure Chrome is running.
- **The extension is out of date, or newer than the module.** Install the extension copy that came with your installed version, then click its reload button in `chrome://extensions`. If the extension is newer, you can update CortexKit instead.
- **A shortcut was refused for an app in the background.** Apps in the background don't reliably receive shortcut keys. The Fonso can use the equivalent button or menu item, or ask for a mouse-and-keyboard takeover.
- **An automation was refused.** A flow can't ask anyone for approval. Give the approval it needs beforehand, as a lasting approval for the Fonso that owns the flow.
