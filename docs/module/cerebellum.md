# Browser and Computer Use

Your Fonso, the AI partner you work with in Alfonso, can use a separate browser, Chrome tabs you hand over, and desktop apps. You decide which sites and apps it can use. Reading public pages in its own browser usually needs no approval. Some actions are always blocked.

## What it does

- **Gives each Fonso a browser of its own.** It starts your installed Chrome with a separate profile for each Fonso, so a sign-in you set up there stays there and never mixes with your own browsing. The Fonso can open pages, read them, take screenshots, scroll, click and type.
- **Works in your own Chrome when you ask it to.** With the Alfonso extension installed in Chrome, you hand a tab to a Fonso and take it back. The Fonso sees only the tabs you hand over and the tabs it opens itself.
- **Uses desktop apps.** It reads an app's window through the interface that the system offers to screen readers, and acts on it: pressing buttons and menu items, writing into fields, typing, sending key shortcuts, opening apps and waiting for something to appear. Most of this happens without bringing the app to the front.
- **Takes over the mouse when you allow it.** For the few things that need the real pointer, a Fonso can move, click, drag and scroll where the platform supports it (see below). Once it sees you touch the mouse or keyboard, it sends nothing further.
- **Reads your calendar, reminders and contacts on macOS and Linux, and your messages and mail on macOS**, when you turn that on for a Fonso and choose what it may read. In your calendar, reminders and contacts on macOS, it can also make changes if you allow that separately.
- **Works with your notes in Apple Notes on macOS**, in the folders you choose: it reads them and, if you allow that separately, adds, changes and deletes notes.
- **Looks after the mail to one of your addresses in Apple Mail on macOS**, when you assign that address to a Fonso. It's told about new mail and can read it, and sees nothing else of your mail.
- **Writes emails in Apple Mail on macOS**, when you turn that on for a Fonso: drafts and new emails. You see each email on a card before it goes out, unless you always allow emails to that person.
- **Exports pictures from Photoshop on macOS**, when you turn that on for a Fonso. It can see the names of the documents you have open there and save one of them as a PNG or JPEG in Pictures › Alfonso.
- **Hands sign-ins to and from the Credential Vault.** You can sign in to a site in a fresh, empty browser window and have the signed-in session saved in the vault, and a Fonso can fill a sign-in form in its own browser from a login saved in the vault without ever seeing the password.
- **Keeps a log** of what your Fonsos do in browsers and apps: which Fonso, which site or app, which action and how it ended. It never keeps typed text or anything from a page or window.

In both the Fonso's own browser and the Chrome tabs you hand over, a click, typing or a key press reports what changed in the page outline, which is the list of texts and controls that the Fonso reads: `+` new, `~` changed and `-` gone. A new document gets a new outline. The report is limited to 4 KB and withholds credential and payment field values. If the page is still settling, the reply says so. A text snapshot shows an open modal dialog first, with its text and controls expanded.

Screenshots fit within 1568 pixels on their longest side and 1.15 megapixels. A pixel click uses the coordinates and dimensions of the image the tool delivered. To see more detail, the Fonso can capture a smaller region of a prior screenshot and click using that region image's own coordinates.

Other modules it works with:

- **Agent Coordination** is how Fonsos reach it: they get its two tools, one for the browser and one for desktop apps, through Agent Coordination.
- **Approvals** shows its approval cards, and you answer them there.
- **The vault** receives the signed-in sessions it captures and supplies the saved logins it fills in.
- **Chat Views** shows each browser and desktop action as a row in the conversation.
- **Agents and Projects** supplies each Fonso's name and picture, which it shows on the Fonso's cursor.
- **Automations** can run browser and app actions in a flow, within approvals you have already given, since nobody is there to answer a card.
- **Backup and Restore** includes approvals, but leaves out the log of actions. It also leaves out browser profiles because they hold signed-in sessions.

## How to use it

### Let a Fonso browse in its own browser

1. Install Google Chrome Stable if it isn't already installed. Setup has turned the Fonso's browser on. If you turned it off, choose **Automatic** under **Own browser for each Fonso** in Settings and restart Browser and Computer Use with `ck module restart cerebellum`.
2. Ask your Fonso to do something on a site. When it needs your approval for that site, an approval card appears in the Alfonso apps.
3. Choose how long the approval lasts, or decline.

In its own browser, a Fonso can read public pages, click ordinary buttons and follow links without asking. When signed out, it can also type and edit ordinary fields on public sites. While you have the Fonso's window, its browser counts as signed in everywhere. When the Fonso takes it back or time runs out, only sites where you may have signed in still count as signed in. If the browser closed or couldn't be checked at the end of any handover, typing keeps asking everywhere. A sign-in you make without a handover isn't noticed. This access is independent of any site permission. It does not apply to tabs in your Chrome.

Actions the browser recognizes as lasting changes, sign-in or payment submissions, and access to private sites need approval. A site can save changes automatically after a click or edit.

The Fonso's browser closes automatically after a period of inactivity (see `/browser/browser_idle_timeout_minutes`).

### Hand a tab in your own Chrome to a Fonso

1. Install the Alfonso extension in Chrome (below).
2. In Chrome, click the extension's toolbar button, **Hand this tab to a Fonso / take it back**, or right-click the page and choose **Hand tab to a Fonso / take it back**. The tab stays in its window and joins that window's blue tab group named **Fonso**. You can also drag a tab into such a group.
3. If an existing approval does not cover the site and action, the Fonso asks for permission. Approving a site in your Chrome does not approve it in the Fonso's own browser, or vice versa.

Chrome shows a debugging bar while the Fonso acts. To take a tab back, click the toolbar button again or drag the tab out of the **Fonso** group. Tabs outside these groups are invisible to the Fonso.

You can also ask the Fonso to return one tab you handed over and keep working in the others. The tab stays open in Chrome. Returning it doesn't change your site permissions.

If you click or type in a shared tab, your Fonso must read the page again before acting.

### Install the Alfonso extension

The Alfonso extension works with Google Chrome Stable:

- **On macOS,** without any condition.
- **On Windows,** when Chrome is installed for everyone on the computer, in `Program Files`. It doesn't work with a Chrome that was installed for your account only.
- **On Linux,** when Chrome was installed from Google's `.deb` package (as on Ubuntu and Debian) or `.rpm` package (as on Fedora, openSUSE and RHEL). Debian's and Fedora's own Chromium packages work, too. With a `.deb` package it needs Linux 5.3 or newer, with an `.rpm` package Linux 5.6 or newer (`uname -r` prints yours); Ubuntu 22.04, Debian 12 and RHEL 9 are new enough. It doesn't work with Chrome or Chromium from Snap or Flatpak.

It isn't in the Chrome Web Store yet, so you load it from a folder on your computer. Setup has already put it there: the folder `cerebellum-extension` in CortexKit's data folder:

- macOS and Linux: `~/.local/share/cortexkit/cerebellum-extension`
- Windows: `%LOCALAPPDATA%\cortexkit\cerebellum-extension`

1. Open `chrome://extensions` in Chrome.
2. Turn on **Developer mode**, click **Load unpacked**, and choose that folder. It's hidden on macOS and Linux: in the file dialog, press Command-Shift-G on macOS or Ctrl+L on Linux to type its path. If the dialog on Linux opens at **Recent**, click **Home** first, otherwise **Select** stays grey. On Windows, paste the path into the dialog's address line. Chrome lists the extension as **Alfonso**.
3. If you installed Chrome after CortexKit, on a Mac the connection registers by itself after you open Chrome once. You can also register it by hand; on Linux and Windows, run the command below:
   - macOS and Linux: `~/.local/share/cortexkit/bin/ck-cerebellum-native-host --register`
   - Windows, in the Command Prompt: `%LOCALAPPDATA%\cortexkit\bin\ck-cerebellum-native-host.exe --register`

After an update of Browser and Computer Use, click the extension's reload button on the same page.

If you didn't install with `ck setup`, unzip `ck-cerebellum-extension-<platform>.zip` from the release into a folder you will keep, choose that folder in step 2, and always do step 3.

Chrome 137 and later ignores the `--load-extension` command-line switch, so don't use it to install the extension.

### Approve a site or an app

Approval cards appear in the Alfonso apps. A site card names the access level. The levels are the same in both browsers, but approvals for the Fonso's browser and your Chrome are separate.

When you stop a Fonso, its open approval cards close unless another action still needs the same answer. If the Fonso runs out of time or a program ends on its own, you can still answer its cards before they expire.

- **Browse:** Read pages, follow links and click ordinary buttons.
- **Edit:** Also type and change form fields.
- **Full site access:** Also make lasting changes, such as saving, sending and posting. This includes submitting sign-in and payment forms and forms the browser couldn't check for sensitive fields. The Fonso still can't type directly into password or payment fields.

A site can save changes when the Fonso clicks or types. These limits apply to the Fonso's actions, not to how the site responds.

With **Ask by level**, the card asks for the level the action needs. If a later action needs more access, the Fonso asks again. With **Full site access**, the default, the card asks once for everything on the named sites, also when the Fonso only wants to read. To be asked for Browse first, choose **Ask by level**. Check the sites and level under each choice:

- **Allow on [sites] for up to 30 minutes, without subdomains** covers only the exact sites named on the card. The clock starts when Approvals accepts your answer on the requesting computer. Time asleep counts. Using the permission or changing the clock doesn't extend it. Restarting Browser and Computer Use ends temporary access, but restarting Chrome alone doesn't.
- **Always allow** survives both restarts. The card says whether it covers only the exact site or the domain and its subdomains. Domain access applies only over HTTPS on port 443. For public sites in the Fonso's own browser, it counts on every computer that was paired with this one when the card was made. Where it counts on one computer only although you have several, the choice says **on this computer only**.
- **All public websites**, under **Danger zone** when offered, covers Browse or Edit, never Full site access. On Slack, Discord and Telegram, this permission only covers reading, even if you gave it before. To go beyond reading with an approval, the Fonso needs one that names the site. Its own browser can still read and click on public sites without an approval, as before. Cards for these chat sites don't offer the all-public-websites choices. The wide permission also doesn't cover addresses without a domain name, such as `203.0.113.7`, addresses with a port of their own, such as `example.com:8443`, or anything in your own network; for those the Fonso asks.
- **Don't allow** refuses the request. An unanswered card also expires without granting access.

If the computer's clock moves back and Approvals can't establish which answer came last, Browser and Computer Use leaves the existing permission unchanged. You can still withdraw it in Permissions.

On the Permissions page, a website row names the site and access level, for example **github.com: Browse · Your Chrome**. Its line says where it counts: "github.com without its subdomains, in your Chrome." For access across public websites, the heading can say **All public websites: Browse**. If it ends early after a restart, the row says so.

An app card asks to **Allow access to** the app, for reading and acting inside it. Depending on who is asking, it offers **Allow** the app **for 30 minutes** or **Allow once, only for this one action**, **Always allow** the app, the whole computer for 30 minutes or always (marked as risky), and **Don't allow**. If an app's code signature changes after you approved it, the card says so. A permission for 30 minutes also ends when Browser and Computer Use restarts.

On Linux, an app's name on the screen and the exact name of its package both work. For a running app, you can also use an unambiguous name from the running-app list.

When a Microsoft Store app closes, the Permissions page may show its registered name, such as **Microsoft.WindowsCalculator** instead of **Calculator**. If Windows can’t verify the app and its publisher, or the package contains several apps, the page shows the full app ID. The details always include that ID.

Some programs run many different apps, such as Python, Java or Node. For those there's no **Always allow**, because one yes would count for every app that runs in them: on Windows the permission lasts until the program closes, on macOS 30 minutes. On Linux a Fonso can't use them as apps.

A terminal, such as Apple Terminal, Windows Terminal or GNOME Terminal, is different, and so is a program in a console window of Windows, such as `ssh` or `wsl`: in it a Fonso can run any command as you. Its card says so and offers 30 minutes at most, for the terminal or for the whole computer. If you have already always allowed the whole computer, the card offers only the terminal. A terminal that you always allowed in an earlier version asks again. An editor with a terminal inside, such as VS Code, and an app that can run scripts, such as Shortcuts, count as ordinary apps.

**Always allow the whole computer, with exceptions** doesn't cover terminals, Slack, Discord or Telegram. **Allow the whole computer for 30 minutes** still covers them. A Fonso can write as you in those chat apps, so it asks even if it only wants to read. You can still choose **Always allow** for a chat app when the card offers it, and approvals you gave on a card for that app still count.

### Approve a mouse takeover

Moving, clicking, dragging and scrolling with your real pointer need your approval. The card asks, for example, "Allow use of your mouse in Notes for 30 minutes?" With **Allow in Notes for 30 minutes**, this Fonso can use your mouse in that app until the time is over, also in a program it runs for your chat. You'll see **Mouse control in Notes** on the Permissions page, where you can withdraw it. It ends earlier if the app closes or Browser and Computer Use restarts.

If you set **Approval for using your mouse** in Settings to ask for every action, you get the **Allow mouse and keyboard control** card instead. **Allow your mouse and keyboard once, only for this one action** covers that one action only; the next one asks again.

Each pointer action is checked on its own even under a longer approval, so an approval never lets an action repeat by itself.

Once a takeover sees you touch the mouse or keyboard, it sends nothing further, and nothing is sent if you used them in the last second. It then tries to release any button it was holding; on Linux X11 that release can fail (see below), and the result is reported as unknown.

### Hand a sign-in to your Fonso

When a Fonso reaches a sign-in page in its own browser, it can hand the window to you. The browser comes to the front, you sign in, and the Fonso takes the page back when it sees the sign-in finish, when the Fonso resumes, or after 10 minutes. While you have the window, the Fonso can't act in that browser.

To save a sign-in in the Credential Vault, a Fonso can ask you to sign in once in a new, empty browser window. Your own browser isn't touched. After you sign in, the session is checked against a page of that site, the temporary window and its folder are deleted, and only then is the signed-in session saved in the vault. Fonsos later use it without seeing it.

A Fonso can also fill a sign-in form in its own browser from a login you saved in the vault. It names the saved login and the fields; it never sees the password, and the vault asks for your approval. The Fonso's browser doesn't save passwords, so that no login gets into it past the vault. If you allow the login for signing in, you aren't asked again about the sign-in button: the Fonso can press the button of the form it just filled once, and so can a worker of the Fonso if your approval covers it. Closing a cookie notice or opening the sign-in box makes no difference. It asks as usual if it typed or clicked anything else in that form, if the page changed the form in the meantime, if the form goes to another site or has more than one button that sends it, or if you have just answered **Don't allow** for that site.

### Let a Fonso read your calendar, reminders, contacts, messages or mail

This works on macOS; on Linux for calendar, reminders and contacts. Each of the five is an ability that you turn on for one Fonso at a time.

1. In the Alfonso desktop app, right-click the Fonso in the list on the left and choose **Details…**. In the row **Made of**, press **Change…** and open the tab **Abilities**.
2. Tick the box beside the ability, for example Calendar, and choose below it what the Fonso may read: single calendars, reminder lists, contact groups or mailboxes. For Messages, choose all chats or the phone numbers and addresses you list. In Apple Mail, you can also allow an entire account, including new mailboxes; Junk, Spam and Trash normally stay out unless you pick them separately.
3. Press **Save** and confirm that it's you.
4. Only on macOS: it asks for its own permission the first time. Calendar, Reminders and Contacts each ask once. Messages and Mail need **Full Disk Access** for the small helper app **Mail and Messages for Fonsos**; Alfonso shows you where to turn it on.

You can also just ask your Fonso for something in your calendar. It then sends you an approval card for the ability.

A Fonso sees only what you chose. If you listed single people in Messages, it sees a group chat only when you listed everyone in it. It can't send, change or delete anything, unless you allow changes as described below. What it reads goes to the AI model it works with, like everything else it reads.

To stop it, untick the ability on the same page and save, or press **Revoke** beside it in the list **Permissions** on the page **Computers**.

### Let a Fonso change your calendar, reminders or contacts

This works on macOS.

1. Turn on Calendar, Reminders or Contacts for the Fonso as above.
2. Below what it may read, tick **May also make changes**. Press **Save** and confirm that it's you.

A Fonso can create, edit and delete events, reminders and contacts, and mark reminders as done. It asks for every change on a card that shows the whole change. For some kinds of change, the card also offers to always allow them in that one calendar, list or group; this asks to verify that it's you, and you can revoke it on the page **Permissions**. Deleting asks every time, and so does every change that can reach other people, such as an event with invitees.

Some things can't be changed this way: events and reminders that repeat, events that someone else organizes, and contacts that are also in a group you didn't choose.

### Let a Fonso work with your notes

This works on macOS, with the Notes app.

1. Turn on **Notes** for one Fonso, in the same place as above, and choose the folders. A folder doesn't include the folders below it.
2. The first time, macOS asks whether Browser and Computer Use may control Notes. Choose **Allow**. If you declined, turn it on in System Settings > Privacy & Security > Automation.
3. To let the Fonso add, change or delete notes, too, tick **May also make changes**. This needs the permission that desktop apps need (see [Features](#features)).

Each change comes as a card that shows it. For adding and changing, the card also offers to always allow it in that folder, unless the folder or note is shared or this can't be told. Deleting asks every time; Notes keeps a deleted note in Recently Deleted for up to 30 days.

A Fonso never sees locked notes; it only learns how many there are in a folder. It can't tick an item in a checklist, and it can't read what's in an attachment. While you are using Notes yourself, it waits with changes to a note. If Notes is open behind your other windows, you may see it show the note for a moment.

### Give a Fonso the mail to one address

This works on macOS, with the accounts you set up in Apple Mail.

1. In the details of the Fonso, open the page **Mail** and choose one of your addresses.
2. If you like, add rules, such as who the mail has to come from. Press **Assign** and confirm that it's you.
3. Keep Mail open. The first time, macOS asks whether Browser and Computer Use may control Mail. Choose **Allow**.

The Fonso is told when new mail for that address arrives in the inbox. It can read each of those emails by itself, without attachments, and never the rest of your mailbox or of a conversation. It can't answer, move or delete them. As long as it looks after an address, the other ways to your mail, **Apple Mail** and **Writing in Apple Mail**, are off for it.

If the hub can't be reached, Fonsos without a limit can still use Apple Mail once this computer has read the limits for your group, and Fonsos with a limit stay limited. Mail for an assigned address waits until the hub can be reached again.

### Let a Fonso write emails in Apple Mail

This works on macOS, with the accounts you set up in Mail.

1. Turn on **Writing in Apple Mail** for one Fonso, in the same place as above.
2. Keep Mail open. Alfonso doesn't open it by itself.
3. The first time, macOS asks whether Browser and Computer Use may control Mail. Choose **Allow**. If you declined, turn it on in System Settings > Privacy & Security > Automation.

Drafts are saved in Mail without a card. An email that goes out comes to you as a card first, with every recipient, the subject and the text. If it goes to one person only, the card also offers **Send, and always allow** this Fonso **to email** that address, which asks to verify that it's you. You can revoke it on the page **Permissions**. If Mail is set to add a copy to yourself to every message, that copy goes along, although the card doesn't list it. If Mail copies to another address of yours than the one that sends, the Fonso can't send.

Two things are due to Apple Mail:

- **An email's text stands in Mail's list of signatures for a moment**, under a name that begins with "Alfonso temporary text". If Mail quits just then, it can stay there; Alfonso removes it later, and `ck doctor` tells you as long as it may still be there.
- **On macOS 27, Mail stops answering programs after 63 emails made by programs**, until it's restarted. Alfonso stops before that. If an email you allowed is waiting and nobody has used the computer for five minutes, Alfonso quits Mail and opens it again. It doesn't do that while an email is open in Mail. Otherwise the Fonso asks you to restart Mail.

### Let a Fonso export pictures from Photoshop

This works on macOS.

1. Turn on **Photoshop export** for one Fonso, in the same place as above.
2. Open Photoshop and the document. Alfonso opens neither.
3. The first time, macOS asks whether Browser and Computer Use may control Photoshop. Choose **Allow**. If you declined, turn it on in System Settings > Privacy & Security > Automation.

The picture goes to the folder **Alfonso** in your Pictures. It never replaces a file there: a second `cover.png` becomes `cover 2.png`. The picture in your document and its file stay as they are. Photoshop can still count the document as changed, and ask whether to save it when you close it.

Only RGB documents with 8 or 16 bits per channel can be exported for now. For any other one, such as a CMYK document, the Fonso tells you why it can't.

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
| Windows | Yes | Yes | Mostly; see below |
| Linux (X11) | Yes | Yes | Partly; see below |
| Linux (Wayland) | Yes | Yes | Partly; see below |

On a Mac, it needs macOS 15, 26 or 27.

Where the platforms differ:

- **Fonso's own browser** needs Google Chrome (the Stable version). Other browsers from the Chrome family don't work for it. On Linux, Chrome must come from Google's `.deb` or `.rpm` package, not from Snap or Flatpak, and it needs a desktop: on a server without one, a Fonso has no browser of its own.
- **Saving a sign-in in the Credential Vault** works on macOS and Windows. It isn't available on Linux.
- **Copying a sign-in from another browser on this computer** into the Fonso's browser works on macOS only, from Chrome, Chrome Canary, Brave, Edge, Chromium and Arc. Safari's sign-ins can't be copied. On Windows, Chrome protects saved sign-ins so that only Chrome can read them.
- **Desktop apps on Windows** can be listed and opened, read, pressed, written into, waited on, and pictured one app window at a time. Typing and shortcuts work; the app comes to the front for a moment and your app comes back. With your approval, a Fonso can move and scroll the real mouse. It can't click or drag with it yet: it presses buttons and menu items by name instead, or by their place in a picture. Apps from the Microsoft Store, such as Calculator, work after you have opened them; a Fonso can't open them. A program that runs as administrator can't be used. [Desktop apps on Windows](https://github.com/cortexkit/cerebellum/blob/main/docs/windows-desktop.md) has the details.
- **Desktop apps on macOS** need two permissions for **Browser and Computer Use**: Accessibility and Screen Recording, granted in System Settings > Privacy & Security. Screen Recording is only for pictures of app windows: without it, a Fonso can still read apps, press buttons, type and send shortcuts. Newer versions of macOS call the Accessibility page something else: **Device Control and Data Access** in macOS 27.0 to 27.2, and **System & App Protection Override** from macOS 27.3 on. There, macOS also has a page named Accessibility, but only for screen readers and similar apps. Messages from Browser and Computer Use name the page of your macOS. From macOS 27.3 on, you press **+** there and choose Browser and Computer Use, which stands under "Recently Requested". Then macOS offers two buttons: choose **Override System Protections**, not the blue **Choose Apps**. After that, macOS shows five warnings to confirm and asks for your Mac's password. With single apps chosen, Browser and Computer Use can't tell when you use the keyboard yourself, so it doesn't control any app. Reading, pressing, writing into fields and typing work with the app in the background. A shortcut (with Command, Control or Option) sent to an app in the background needs a mouse-and-keyboard takeover approval, which brings the app forward briefly.
- **Reading Calendar, Reminders, Contacts, Messages and Mail** isn't available on Windows. On Linux a Fonso can read calendars, task lists and address books that are in the desktop's shared store (Evolution Data Server, which GNOME Calendar, GNOME Contacts and Evolution use), while that service is running; if a Fonso can't reach it, open your calendar app once. On macOS all five work. Two small helper apps do the reading there: **Calendars and Contacts for Fonsos** for the first three, and **Mail and Messages for Fonsos** for the other two. Setup puts them beside Browser and Computer Use; leave them there. Give **Full Disk Access** (System Settings > Privacy & Security) only to **Mail and Messages for Fonsos**, not to the other two. From macOS 27.3 on, it doesn't need the whole disk. macOS doesn't list the app by itself: press **+** under System Settings > Privacy & Security > Files & Folders and add it, then press **+** in the window that opens and choose the folder. For Mail that is `Mail` in your Library folder, for Messages it is `Messages`. macOS starts with the whole Library folder chosen, so choose the one folder in the list. To see names, add `Accounts` for Mail and `Application Support/AddressBook` for Messages. If you build from source, the readers stay off: only a release that passed their security review contains them.
- **Opening an app on macOS** asks an app that's already running without a window to open one without bringing it forward; if the app doesn't respond, the Fonso will ask you to open its window.
- **X11 and Wayland** are the two ways a Linux desktop puts windows on the screen. `echo $XDG_SESSION_TYPE` in a terminal prints which one yours uses.
- **Desktop apps on Linux (X11)** can be listed and opened, read, pressed, written into, waited on, and pictured one app window at a time. Typing and shortcuts work and can bring a background app forward; returning to the previous window is conditional. Mouse takeover can move, click, drag and scroll with your approval. Clicking, scrolling or pressing at a screen position, and pictures of the whole screen, aren't available.
- **Desktop apps on Linux (Wayland)** can read an app's contents, press, write into fields, list and open apps, and wait. Wayland doesn't let a program confirm where typed keys or pointer movements land, so typing, shortcuts and mouse takeover are refused, and pictures of windows aren't available.
- **Desktop accessibility.** On Linux, allowing a Fonso to use an app switches on the desktop's accessibility support if it's off. It stays on when you take the permission back; to switch it off, run `gsettings set org.gnome.desktop.interface toolkit-accessibility false` in a terminal.
- **The Fonso's cursor and preview**, which show where a Fonso is working, are shown on macOS only.
- **Locked screen.** Desktop actions are refused while the screen is locked, and an action that is running when you lock it stops. The Fonso's own browser keeps working. On Linux, this works with the desktop's own screen lock: GNOME, Plasma and others that report the lock to the system. Simple lockers such as i3lock or slock usually don't report it, so a Fonso can still read apps, press buttons and write into fields while one of them is showing.

## Security

### What it can reach

- **Separate browser profiles**, one per Fonso, kept apart from your own browsing.
- **Only the Chrome tabs you hand over**, plus tabs a Fonso opens in the **Fonso** group. Other tabs are invisible to it. The extension connects to CortexKit through a channel only your account can open. Text reads mask some field values as a help, not a promise: a picture can still show them.
- **Site and app permissions** for each Fonso, separate from ordinary public browsing in its own browser. Captured sign-ins go straight to the Credential Vault. Saved logins can be filled only in the Fonso's own browser.

On Linux with X11, desktop actions reach only the screen of your own signed-in session. How that is checked, and what happens to the keyboard focus, is described for technical readers in [Desktop apps on Linux (X11)](https://github.com/cortexkit/cerebellum/blob/main/docs/linux-x11.md).

### What it stores, and where

Its data folder is `cortexkit/cerebellum` inside your data folder: `~/.local/share` on macOS and Linux, `%LOCALAPPDATA%` on Windows, or `XDG_DATA_HOME` when that is set. It holds:

- **A log of actions** in the `activity` folder: which Fonso, which site or app, which action and how it ended. It never keeps typed text or anything from a page or window. The log holds up to 10 MB and stays on this computer. You can delete the folder at any time. When you delete a Fonso, its lines stay in the log until newer ones push them out.
- **Browser starts**, so Cerebellum knows which browser is running with which profile.
- **Your approvals** for sites, apps, abilities and the whole computer, and a list of sites your Fonsos have signed in to in their own browsers (site names only, not sessions). For an ability, this includes what you chose, such as a calendar's internal number or a phone number in Messages.
- **Which permissions were revoked** for sites, apps and the whole computer (`journal/permission-removals.json`), with the Fonso, the site or app, and the time, so that no answer you gave earlier brings them back. Each one stays in this file for a week. After that it's deleted at the next start, or when you revoke the next one.
- **Permissions that count on several of your computers** (`journal/fleet-permissions.json`): for websites and for sending emails with Apple Mail. They are signed by your phone or computer, and the revoked ones are kept with them. For emails they hold the addresses. Beside them, in the folder `fleet-guard`, are two codes: one says which revoked permissions this computer knows, the other in which file, in which folder and on which computer it was written.
- **A revoked permission that couldn't be read** (`journal/grant-revokes-unread.json`): if Browser and Computer Use couldn't understand which permission was revoked, saved approvals don't count after a restart either. A newer version clears this mark once it has read all that waits. The same version clears it after eight days when nothing waits any more, or when the same message comes again and can be used.
- **Which Fonsos read private content, and when**, without the content. Other parts of CortexKit use this to protect it.
- **To whom your Fonsos may send emails without asking**, with the addresses.
- **For which macOS permissions it restarted itself**, so that it doesn't do that again and again when a restart doesn't help.
- **Two short notes about Apple Mail**: that an email's text may still be among Mail's signatures, and that Alfonso is restarting Mail.
- **What you allowed for changes** to calendars, reminders, contacts and notes, with the calendar, list, group or folder each permission is for.
- **How far a Fonso was told about new mail** at an address you assigned to it, and which Fonsos may see only assigned mail. This holds codes and times, but no address, sender, subject or text.
- **Approval cards you haven't answered yet**, with the site or app each one is about.
- **Installed abilities**, and working records without any content: which calls were answered (48 hours), rows waiting to be shown in the conversation (at most a day; each names the action, and the site or app), and how long apps took to start and to return to the front.
- **Fonsos that moved** to or from another computer: the steps of the move, and which Fonsos have left this computer.
- **Browser profiles** for your Fonsos, including signed-in sessions.

CortexKit backs up the record of browser starts, your approvals and which ones were revoked, unanswered cards, the notes about private content, the addresses you allowed for emails, the notes about Apple Mail, the records of moves, and how long apps took to start.

CortexKit leaves out the entire Fonso browser folder, including the profile index and the list of sites your Fonsos have signed in to. It also leaves out the log of actions, installed abilities, what you allowed for changes to calendars, reminders, contacts and notes, how far a Fonso was told about new mail, the rows waiting to be shown and how long apps took to return to the front. On a Mac, the backup omits the record of which new permissions prompted Browser and Computer Use to request a restart.

The record of recent actions stays on this computer and isn't part of CortexKit backups, so bringing back a backup can't make an action run twice. If `ck doctor` says that this record is missing or can't be read, delete the folder `calls` in the data folder and run `ck module restart cerebellum`. Do it only when no Fonso is in the middle of an order, an email or a form: after that, nothing remembers whether it already went out.

CortexKit also leaves out the `fleet-guard` folder. On macOS, Time Machine leaves it out too. After a restore, shared permissions pause and your Fonsos ask again until Connected Devices reports which permissions you revoked. Copying the data folder or moving to a new computer also pauses shared permissions.

During the pause, your Fonsos ask before sending each email, even to addresses you always allow on this computer. When the check finishes, permissions that Connected Devices knows you revoked stay revoked. If only this computer knew about a revocation and the restore erased it, revoke the permission again.

Browser and Computer Use cannot detect a restore that rolls back an entire disk or virtual machine, including a return to a snapshot. It also cannot detect a program overwriting the files in place.

If a computer leaves your group of computers, or joins another one, the permissions that were shared in the old group end on it. When the computer comes back into the group, what counts in the group counts there again.

A computer that is off or offline keeps its shared permissions until it's on again and has heard that you revoked them.

On a Mac, Browser and Computer Use excludes the Fonsos' entire browser folder from future backups to the Time Machine disk. This keeps the profile index and list of signed-in sites together with the profiles they describe. After a restore from such a backup, each Fonso starts with an empty browser. Sign in again where needed. If the exclusion cannot be confirmed, the Fonso's browser does not start and a login cannot be imported.

This does not change your personal Chrome profile, earlier backups or other backup programs. Local snapshots on the Mac may still contain the folder.

Its settings live in `cortexkit/cerebellum.jsonc` inside your configuration folder: `~/.config` on macOS and Linux, `%APPDATA%` on Windows, or `XDG_CONFIG_HOME` when that is set.

**Sign-in captures** use a new, empty browser profile in a temporary folder, which is deleted before the signed-in session is saved in the vault. If the folder can't be deleted, nothing is saved. On macOS the folder is in the system's temporary folder, and before the browser starts it is confirmed to be excluded from Time Machine. On Windows it is under `%LOCALAPPDATA%\Temp\ck-cerebellum-capture`; it is left out of Windows' own backups but not out of other backup programs, for the few minutes it exists, and the approval card says so.

### What it asks you to approve

- **Each site**, at the Browse, Edit or Full site access level shown on the card. The Fonso's own browser and your Chrome are approved separately.
- **Submitting sign-in, payment or unchecked forms**, which requires Full site access for that site. An approval for all sites never covers those submissions. A saved login that you allow for signing in covers sending the form it was filled into, once. On a page without a form, the click that signs in counts as an ordinary click. The permission for the saved login is what allows it.
- **Sites that aren't on the public internet**, such as addresses on your local network, which always need an approval for that exact site. In the Fonso's own browser there is one exception: a page shown inside another page comes with the site you allowed on this computer. An approval for `example.com`, also one you gave earlier, lets the Fonso see what `example.com` shows from your own network. If the Fonso asks because of such a page, the card says so. Without such an approval, that page is left out of the text the Fonso reads, and no picture is taken. An approval for all public sites, or one you gave on another computer, isn't enough.
  - Pictures and videos from your own network inside a public page aren't recognized, so they can be in a picture the Fonso takes.
  - A page with a public name that leads into your own network isn't always recognized inside another page.
- **Each app**, for reading and acting inside it. A Fonso can search by part of a name, but it needs the full name or app ID to choose an app. On Windows, the exact program name of a running app also works, with or without `.exe`. The lasting whole-computer permission doesn't cover terminals, Slack, Discord or Telegram; the 30-minute whole-computer permission does. A terminal is approved for 30 minutes at most.
- **Each ability**, for one Fonso and what you chose for it, such as two calendars.
- **Each email** that a Fonso sends from Apple Mail, with its recipients, subject and text, unless you always allow emails to that address.
- **Each change** to a calendar, reminder, contact or note, unless you always allow that kind of change in that calendar, list, group or folder. Deleting is always asked about, and so is a change that can reach other people.
- **Mouse takeover**: moving, clicking, dragging and scrolling your real pointer. You approve 30 minutes in one app, or each action (see `/computer_use/takeover_approval`).
- **Bringing apps to the front** for foreground app use.
- **Signing in with a saved login** from the vault, which the vault asks you to approve.

Automations run with nobody there to answer a card, so a flow can use only approvals you have already given that last; anything else is refused. A flow can't use a terminal at all.

### What it always refuses

No approval allows these:

- **Key combinations that end or lock your session.**
  - macOS: Control-Command-Q, Shift-Command-Q, Option-Command-Esc, Shift-Command-Delete, and the same with Option and Shift added. Also Control-F2 and Control-F8, with any other modifier keys, because they put the keyboard into the menus. What counts is what a key types, not where it is. This is checked in every keyboard layout in your input menu. If you use an input method such as Pinyin, its layouts are checked too.
  - macOS, shortcuts that could turn into another one: macOS can switch the keyboard layout by itself when an app comes to the front. While that is turned on, a shortcut is refused if its key means a different shortcut in another of these layouts. If a layout can't be read, every shortcut with a letter, a number or a sign is refused.
  - macOS, shortcuts you gave to a command in the Apple menu, such as Sleep. If an app doesn't make its Apple menu readable in time, this can't be checked, and the shortcut is sent.
  - Windows: Windows+L, Ctrl+Alt+Delete, Ctrl+Alt+End and Windows+X, even with other modifier keys held.
  - Linux: Alt+SysRq combinations, Super+L, a Super key tap on its own, Ctrl+Alt+L, Ctrl+Alt+Delete, Ctrl+Alt+Backspace, Ctrl+Alt+F1 to F12, and the power, sleep, suspend, hibernate, log-off and screensaver keys.
- **Menu items that end or suspend your session or empty the Trash**, such as log out, restart, shut down, force quit, lock screen and sleep. On macOS that covers the whole Apple menu in every app, and any menu item whose keyboard shortcut is one of the refused key combinations, in any language. While an app on macOS shows an open menu, a Fonso can't send it any key except Esc, because arrow keys and Return would reach those items too.
- **Typing into password and payment card fields** in a browser, and into password fields in an app (with limits on macOS and Windows, see [Known limits](#known-limits)). A Fonso asks you to enter those yourself, or hands you the sign-in page.
- **The Alfonso desktop app** on every platform, iPhone Mirroring on macOS and Phone Link on Windows, because you confirm actions yourself there. Neither Fonsos nor their workers may read or act in them.
- **The system's own windows for permissions and passwords.** On macOS: the question whether a program may, for example, read your Downloads folder, the prompts for a password or Touch ID, and Notification Center. On Windows: the windows for signing in, for passwords and for warnings about a program. This also holds with a permission for the whole computer.
- **Pages that aren't web pages**, such as `file://` and `chrome://` addresses.

### Known limits

Other user accounts on the same computer can't reach a Fonso's own browser, your handed-over Chrome tabs, or desktop control, on any platform.

Programs running under your own account are a different matter. They can't be kept out, on any system, and that includes a Fonso's own shell commands. Such a program can, for example, use the sign-ins saved in a Fonso's own browser or interfere with what a Fonso is doing on screen. What this means and how you can protect yourself: [The security model](https://docs.cortexkit.io/how-it-works/security-model).

**Password fields in apps on macOS.** A Fonso looks at the field before it types, and again after every Tab and new line in its text, and stops at a password field. It waits half a second for the app to move there. If a Tab hasn't left a field with one line by then, it types nothing more. If an app takes longer after a new line, or moves to a password field by itself while ordinary letters are typed, the rest of the Fonso's text can land in that field. The Fonso still can't read what's in it.

**Password fields in apps on Windows.** A Fonso looks at the field before it types, after every Tab and new line, and at least every 32 characters, and stops at a password field. If an app moves to a password field by itself while ordinary letters are typed, up to 31 characters can still land there. Some programs draw their own fields and tell Windows nothing about them, as many Java programs, Tk programs and games do. In those a Fonso can't type at all.

**Longer text on Windows.** Typing can stop partway through if the Fonso can't confirm that the text arrived. Check the field before trying again, so you don't enter the same text twice.

**Clicks on a page that moves.** A Fonso looks at the page right before it clicks. If the page moves in the milliseconds after that, whatever is then in that place gets the click, and that can also be a page of another site shown inside this one.

**Shortcuts of other programs on Windows.** A shortcut that another program has reserved with Windows isn't covered by the permission for the app: it needs the one for the whole computer. Windows doesn't tell about every such shortcut, so in rare cases a key can reach the other program.

**When your answer counts.** What you allow on a card counts right away, also if no Fonso is working, the conversation is over or Browser and Computer Use has restarted since. A moment later it's on the Permissions page, where you can revoke it. 30 minutes always count from your answer. **Allow this call once** does nothing if the Fonso has stopped waiting. After a restart, a Fonso asks again about your mouse and keyboard, and for 30 minutes in your Chrome. The card that switches on an ability, such as Calendar, is different: your answer counts while the Fonso waits for it or as soon as it uses the ability again in that conversation, but not after a restart. Then it asks again. In Alfonso's settings you can switch on an ability at any time. With an older version of Approvals, an answer that comes after the Fonso has stopped waiting counts only from its next call in that conversation on.

Once a permission for a site, an app or the whole computer is revoked, no answer you gave earlier brings it back, also not one that allows more, such as all public sites, and not after a restart. The Fonso asks again. This holds for its own browser, for your Chrome and for apps. If it can't tell which came first, it asks again, too. As long as it can't read which permissions you revoked in the meantime, for example right after a start, no answer is saved. That follows by itself as soon as it can. With `signed_apps`, an app whose permission you revoked asks as well, until you allow it on a card again. One exception: an answer for several of your computers counts on all of them, and stands on the Permissions page as soon as it does.

**Company networks.** Some networks reach the internet only through a proxy, or open encrypted connections with a certificate of their own. The Fonso's own browser is Google Chrome, and behaves there as yours does:

- **Proxy:** on macOS and Windows it uses the system's setting. On Linux it uses the variables `https_proxy`, `http_proxy`, `all_proxy` and `no_proxy` of your user session. It can't read the proxy setting of GNOME or KDE.
- **Certificates:** it accepts the ones that Chrome accepts on this computer. On macOS and Windows those are in the system's list, on Linux in your account's own list (`~/.pki/nssdb`).
- **Approvals:** if the proxy runs on this computer or has an address in your private network, Chrome names only that address, never the website's. So nobody can tell that a site is on the public internet, and an approval for all public sites doesn't count there: each site needs its own.

Whoever opens encrypted connections on your network can read what the Fonso's browser sends and gets, sign-ins included, as with your own browser.

**A power cut on Windows.** Windows doesn't confirm that a new folder has reached the disk. If the power fails within seconds of your very first approval, that approval can be gone afterwards, and you're asked again.

**Mouse takeover on Linux (X11).** If another program has taken hold of the mouse, a click can reach that program instead of the app, and in rare cases a mouse button can stay pressed. The Fonso is then usually told that the result is unknown and reads the screen again before it tries anything else. If a button seems stuck, click it once yourself.

**Your window on Linux (X11).** After a Fonso used an app in front, it asks for your window to come back. The window manager decides whether that happens. If it doesn't, click your window.

**Reading on macOS** has two limits:

- If you moved one date of a repeating event far away from its usual place, a Fonso may not be able to open that single date.
- On a Mac, each mailbox is shown with its account name first. The names come from macOS's list of accounts on this Mac.

## Settings

You can change these settings in the Settings screen of the Alfonso desktop app, or in the settings file (see Security). They are your own settings; projects can't change them. App use and approval settings apply to the next call, and the notice about macOS's permission windows changes right away; the other settings apply when Browser and Computer Use restarts, for example with `ck module restart cerebellum`.

### `/health/dispatch_heartbeat_stale_ms`

Hidden former setting. `ck health cerebellum` reports an action as stuck after 2 seconds without progress; this is no longer adjustable. Existing settings files that still set this key load without an error, and its value is ignored, but it must stay a whole number from 1 to 86,400,000.

### `/health/queue_age_stale_ms`

Hidden former setting. `ck health cerebellum` reports an action as stuck after it waits in line for 30 seconds; this is no longer adjustable. Existing settings files that still set this key load without an error, and its value is ignored, but it must stay a whole number from 1 to 86,400,000.

### `/computer_use/agent_cursor`

**Show the Fonso's cursor.** Shows the Fonso's own cursor, with its name and picture, and a preview of where it is working while it acts in an app. Default `true`. The cursor is shown on macOS only. Applies after a module restart. It doesn't widen what Fonsos can do.

### `/computer_use/app_use`

**How apps are used.** `background` (the default) lets Fonsos work in apps without bringing them to the front. `foreground` lets Fonsos bring apps to the front and type into them. You must confirm this wider access unless you already approved the change in Settings. The setting applies to the next app action.

### `/computer_use/app_approval`

If Settings protection is off, `signed_apps` counts only after you confirmed it with "Verify it's you". A Fonso's first use of a signed app asks for that. Without it, each new app asks as with `each_app`.

**App approval.** With `each_app` (the default), each new app asks. The card names the app and, on lines of their own, its publisher and its identifier. The app chooses its name, but not those lines. An unknown publisher is shown as unknown. With `signed_apps`, an attended Fonso can use an app signed by a developer team or the system without asking. Terminals, Slack, Discord and Telegram still ask, even on **Open**. A permission this setting previously gave for one of those chat apps no longer counts. What you allowed on a card stays.

Every app that a Fonso has used without asking is listed for it on the Permissions page, but it's allowed only while the setting says `signed_apps`. When you switch back to `each_app`, or when your settings can't be read, these apps ask again at once, also one that a Fonso is using at that moment. An app whose permission you revoke there asks from then on with `signed_apps`, too, until you allow it on a card. This also holds for an app that you had allowed on a card, and after you switch the setting back and forth. Unsigned and ad-hoc-signed apps still ask, programs that different apps run in, such as Python or Java, always ask, and Fonsos still can't use the Alfonso app, iPhone Mirroring, Phone Link or approval windows. Switching to `signed_apps` applies from the next call on.

### `/computer_use/takeover_approval`

**Approval for using your mouse.** With `each_action`, takeover asks for each action. With `timed` (the default), a takeover approval covers the Fonso's use of your mouse in the same running app for 30 minutes from approval. A program that the Fonso runs for your chat uses the same approval. Using it does not extend it. The approval ends if the app exits, Cerebellum restarts, you return to `each_action`, or you withdraw it on the Permissions page. Takeover still stops when you move the mouse or press a key. Applies to the next call.

Withdrawing an approval stops every action that hasn't started yet. An action that has started can finish. It counts as started from the moment it prepares the app, shortly before its first key or click.

### `/computer_use/permission_notices`

**Tell you when your Mac asks for a permission.** macOS asks in a window whether a program may, for example, read your Downloads folder. The program waits until somebody answers. When such a window has been open for 20 seconds and nobody is using the Mac, your phone gets a notice with macOS's question. You still answer at the Mac; nothing is clicked for you. The notice goes away once the window is closed. It works once "Browser and Computer Use" is allowed under Privacy & Security → Accessibility (macOS 27.0 to 27.2: Device Control and Data Access; from 27.3 on: System & App Protection Override), because macOS shows such a window only to programs with that permission. Default `true`. Only macOS shows such windows, so the setting exists only there. Applies right away.

### `/browser/mode`

**Own browser for each Fonso.** Choose **Automatic** to find and verify Google Chrome Stable when a Fonso needs a browser, or **Off** to disable the Fonso browser. Changes apply after the module restarts. The default is Off: existing installations without an explicit mode become Off at the first restart after upgrade. New installations are set to Automatic by setup. Off doesn't affect tabs you hand over from your own Chrome.

### `/browser/website_approval`

**Website approval.** With `each_site` (the default), the website card leads with approvals for the requested site. With `all_sites`, permission for all public sites comes first when eligible. Sign-in and payment forms, local addresses (also those shown inside a public page), and lasting changes still need site-specific approval. Applies to the next call.

### `/user_browser/website_approval`

**Website approval in your Chrome tabs.** With `each_site` (the default), the card asks per site. With `all_sites`, it offers permission for all eligible public sites in Chrome tabs you hand over. The same exclusions apply as for the Fonso's own browser. Applies to the next call.

### `/approvals/website_access`

**Website access per approval.** **Full site access** (`full_site`, the default) asks once for everything on the named sites: Browse, Edit and Full site access in one approval. **Ask by level** (`by_level`) offers Browse, Edit or Full site access as needed. Until version 0.2.0, Ask by level was the default. With Settings protection on, a computer that had CortexKit before keeps that until you change it. Changing this setting doesn't grant access or change open cards or existing approvals. The safety level you choose in Settings can change this value, too.

### `/approvals/device_check`

Hidden former setting: whether everyday approvals, such as for a website, an app or your mouse, ask you to verify it's you is now set once for all modules in the settings of Approvals, and this value counts only with an older version of Approvals. Default `false`.

### `/browser/executable_path`

Hidden compatibility key. It is still validated in existing settings files but does not choose or enable the Fonso browser.

### `/browser/expected_identity`

Hidden compatibility key. It is still validated in existing settings files but does not determine which browser is trusted.

### `/browser/expected_identity/windows_publisher`

Hidden compatibility key on Windows. It is still validated in existing settings files and has no effect.

### `/browser/launch_handshake_deadline_ms`

Hidden former setting. The browser may take 20 seconds to start, including the system's first check of its signature; this is no longer adjustable. Existing settings files that still set this key load without an error, and its value is ignored, but it must stay a whole number from 1 to 30,000.

### `/browser/termination_grace_period_ms`

Hidden former setting. The browser gets 5 seconds to close by itself before it is stopped; this is no longer adjustable. Existing settings files that still set this key load without an error, and its value is ignored, but it must stay a whole number from 1 to 5,000.

### `/browser/browser_idle_timeout_minutes`

**Close an unused browser after (minutes).** How many minutes the Fonso's own browser may go unused before it closes. Default `10`; from 1 to 1,440 (one day). Applies after a module restart. A longer time keeps the browser and its sessions open longer, but it doesn't let Fonsos do anything new.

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
- `ck-cerebellum-native-host --register` registers the connection between Chrome and CortexKit, which the Alfonso extension needs. It prints nothing when it registers the connection. If you haven't opened Chrome on your Mac yet, it prints “Google Chrome wasn't opened yet. Open it once; Browser and Computer Use connects to it by itself afterwards.” On macOS and Linux it writes Chrome's native messaging file for `com.cortexkit.cerebellum` (on Linux, for both Google Chrome and Chromium); on Windows it writes that file under `%LOCALAPPDATA%\CortexKit\cerebellum` and registers it for Chrome under your user account.
- `ck-cerebellum-native-host --version` prints the native host's version.

## Troubleshooting

### `ck doctor`

On Windows, `ck doctor` checks for leftover Fonso browser sessions regardless of mode. It checks installation permissions only when the user settings file says Automatic, even if an edit is still waiting for a restart. It doesn't start Chrome, report a missing installation, or edit settings. Possible findings:

- "Chrome is installed in a folder that programs running as you can change. The Chrome program file is checked, but other files it loads from that folder are not."
- "Couldn't check whether programs running as you can change your Chrome install."
- "The Chrome set for your Fonsos is not the one installed for everyone on this computer. It doesn't get that install's protection against changes."
- "A Chrome window started for your Fonsos may still be open. Close it, or restart Browser and Computer Use with `ck module restart cerebellum`."
- "Couldn't tell whether a Chrome window started for your Fonsos is still in use."

On macOS and Linux, `ck doctor` and `ck health cerebellum` tell you for seven days when Browser and Computer Use started and found that other accounts on this computer could change your saved permissions, for example after a backup was restored. It closes the folder or file at that start and keeps your permissions. Look through them, because another account may have changed them.

`ck doctor` also checks that its program is installed and that it runs healthy.

On macOS, `ck doctor` tells you when the text of an email may be left in Mail's signatures. Open Mail, and Alfonso removes it if macOS lets it control Mail. You can also delete it in Mail's settings under Signatures.

### `ck health cerebellum`

`ck health cerebellum` shows whether the module is healthy, and if something is wrong, one sentence about what matters most for you and what you can do. It reports itself degraded when an action has made no progress for more than 2 seconds, when an action has waited in line or run for more than 30 seconds, when work it gave up waiting for is still running, when it can't reach CortexKit's message bus, or when its settings were refused or haven't arrived; for settings, it suggests checking `ck config status`. It doesn't start or probe the browser.

When an ability from the Catalog can't be installed because its package breaks a rule, this report names the rule and, when known, the place in the package.

### Common refusals

- **A macOS permission is missing.** Desktop actions on macOS need Accessibility (macOS 27.0 to 27.2: Device Control and Data Access; from 27.3 on: System & App Protection Override, with **Override System Protections** and not **Choose Apps**) and Screen Recording for **Browser and Computer Use**. Accessibility includes noticing your own typing, so Input Monitoring needs no entry. But if **Browser and Computer Use** stands there switched off, switch it on. Grant the permission named in System Settings > Privacy & Security, then try again. If only a new start can use the permission, Browser and Computer Use restarts by itself as soon as no Fonso uses a browser or an app. If it still can't use the permission after that, switch it off and on again, and if that doesn't help, restart the Mac.
- **A Mail read failed.** The Mail reader needs its store files to be readable. Those files may not be readable while Mail is closed, so open Mail and try again.
- **A Fonso can't write or read mail in Apple Mail.** Mail has to be open, and macOS has to allow Browser and Computer Use to control it: System Settings > Privacy & Security > Automation. If Mail has reached its limit for emails made by programs, quit it and open it again.
- **The screen is locked.** Desktop actions are refused while the screen is locked. Unlock it and try again, or have the Fonso use the site's web version in its own browser, which works while the screen is locked. On Linux, only the desktop's own screen lock is recognised, not simple lockers such as i3lock or slock.
- **No usable desktop session on Linux.** Desktop actions need an active desktop session that can be checked; use one.
- **Typing, shortcuts or mouse takeover refused on Wayland.** Wayland doesn't allow them; the Fonso can still read, press and write into fields.
- **Windows isn't signed in.** On Windows, the Fonso's browser can't start unless CortexKit runs in a signed-in Windows session. Sign in to Windows on this computer, then start CortexKit from that session.
- **The Fonso's browser is off.** Choose **Automatic** under **Own browser for each Fonso** and restart Browser and Computer Use. Until the restart, browser status and Fonso actions use the earlier mode.
- **Chrome not found or not verified.** Only Google Chrome Stable is supported. If only Beta or Unstable is installed, browser status is `not_installed` only when every Stable source was checked and confirmed absent. An unreadable Stable source gives `unverified` even if Beta or Unstable is present. `unsupported` means that this version has no Fonso browser for your system, not that Chrome is missing. Checking browser status does not start Chrome.
- **The extension isn't connected.** Load the Alfonso extension in Chrome and make sure Chrome is running. On a Mac, the connection registers by itself after you open Chrome once. You can also run `ck-cerebellum-native-host --register` by hand; on Linux and Windows, run that command to register the connection.
- **The extension is out of date, or newer than the module.** Install the extension copy that came with your installed version, then click its reload button in `chrome://extensions`. If the extension is newer, you can update CortexKit instead.
- **A shortcut was refused for an app in the background.** Apps in the background don't reliably receive shortcut keys. The Fonso can use the equivalent button or menu item, or ask for a mouse-and-keyboard takeover.
- **An automation was refused.** A flow can't ask anyone for approval. Give the approval it needs beforehand, as a lasting approval for the Fonso that owns the flow.
