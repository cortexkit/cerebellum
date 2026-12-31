# ck-cerebellum

> [!WARNING]
> **Alpha.** Cerebellum is in early development.
> Breaking changes will happen between versions, including changes to its settings,
> stored data and interfaces. Pin an exact version if you depend on it.

Browser and desktop control for Fonsos, your AI partners in Alfonso.

Cerebellum lets a Fonso use a web browser and desktop applications on your
computer, under approvals you give. It runs as a module of the CortexKit service
(`ck-subc`), talks only to that service, and holds no credentials of its own. A
Fonso sees two tools: `browser_use` and `computer_use`.

## What it does

**The Fonso's own browser.** Cerebellum starts your installed Google Chrome
with a profile of its own for each Fonso, and drives it over the
DevTools protocol through an inherited pipe, never a debugging port. A login you
set up once in a Fonso's profile stays there. Actions: open and close the
browser, open and claim tabs, navigate, read the page as an outline, take
screenshots, scroll, click, type, fill a saved login from your vault, and hand
a sign-in page to you and take it back.

**Your own Chrome.** With the Alfonso extension installed in Chrome, you can
hand a tab to a Fonso by moving it into the extension's Fonso group. The Fonso
works only in tabs you hand over.

**Desktop applications.** Cerebellum reads an application's accessibility tree
and acts on it: press a button or menu item, write text into a field, type,
send key shortcuts, open and list applications, and wait for a condition. Most
actions run in the background without bringing the application to the front.
Where an action needs the application in front (some shortcuts, a picture of a
covered window), cerebellum brings it forward briefly and switches back to your
application within a fixed time limit. On Linux (X11) it switches back only
when it can prove that is safe (see Platforms). Pointer actions that take over your mouse
("takeover" move, scroll, click and drag) need your approval, for 30 minutes in
one app or for each action, as you choose in the settings. They stop the moment
you touch the mouse or keyboard.

## Approvals

In its own browser, a Fonso can read public pages, click ordinary buttons
and follow links without asking. It can also type on a public site when
signed out. In your Chrome, even reading a shared tab needs site access.

You control site and app access in Alfonso. An approval can cover one site
or app, or a wider group, and can be temporary. Sign-in and payment forms,
sites on `localhost` or a private network, and actions the browser recognizes
as lasting changes need specific approval. A site can save changes even on
an ordinary click or edit.
Cerebellum refuses to type into password and payment fields and blocks key
combinations that would end your session. You can revoke approvals in Alfonso.

Cerebellum keeps a log of what your Fonsos do in browsers and apps: which
Fonso, which site or app, which action and how it ended. It never keeps typed
text or anything from a page or window. The log holds up to 10 MB, stays on
this computer and isn't backed up. You can delete the `activity` folder in
Cerebellum's data folder at any time. When you delete a Fonso, its lines stay
in the log until newer ones push them out.

## Platforms

| | Fonso's own browser | Your Chrome | Desktop applications |
| --- | --- | --- | --- |
| macOS 15, 26 and 27 | Yes | Yes | Yes |
| Linux | Yes | Yes | Partly (see below) |
| Windows | Yes | Yes | Mostly (see below) |

The Fonso's own browser needs Google Chrome (the Stable version), and on Linux a
desktop to open its window on. "Your Chrome" needs a Chrome that is installed
for everyone on Windows, and on Linux one from Google's `.deb` package (with
Linux 5.3 or newer) or `.rpm` package (with Linux 5.6 or newer). The
[module page](docs/module/cerebellum.md#install-the-alfonso-extension) says how
to connect your own Chrome.

On macOS, desktop control needs Accessibility, Screen Recording and Input
Monitoring permission for "Browser and Computer Use", granted in System Settings.
A build of your own is listed there as `ck-cerebellum`.

On Windows, a Fonso can list and open apps, read an app's contents, press
buttons and other controls, write into fields, take pictures of an app's
windows, type, send shortcuts, and, with your approval, move and scroll the real
mouse. It can't click or drag with the mouse yet. It can use packaged apps such
as Settings or Calculator after you open them, but can't open them for you.
Windows must report a healthy Store or System package, not a development
registration. Browser and Computer Use checks that the running program was
started from the registered install folder and refuses packages that declare
external or user-modifiable installation locations. It also refuses Windows
Security and the protected sign-in and lock screens, even with your approval.
[Desktop apps on Windows](docs/windows-desktop.md) has the details.

In builds that enable reading Apple Mail mailboxes or Messages chats on macOS,
those readers require system SQLite 3.37 or newer. Older versions do not provide
the table information needed to verify the stores' schema, so the readers
report the stores as unsupported rather than reading them.

On Linux, a Fonso can list and open apps, read an app's contents, press
buttons and other controls, write into fields, and wait for a change. On X11 it
can also take pictures of an app's windows, type and send keys, and, with your
approval, move, click, drag and scroll the real mouse. On Wayland it
can't take pictures, type or use the mouse. On both, clicking or scrolling at a
position on the screen, and pictures of the whole screen, are not available.

### What other programs on your computer can do

Other user accounts on the same computer can't reach a Fonso's own browser, your
handed-over Chrome tabs, or desktop control, on any system.

Programs running under **your own** account are different:

- **macOS** keeps them out of the Fonso's own browser and of cerebellum itself.
- **Windows and Linux** can't. A program running as you can read the sign-ins
  in a Fonso's own browser, pose as the Alfonso extension, and
  interfere with what a Fonso is doing on screen. Cerebellum makes this harder,
  but no program running inside your account can fully stop another one.

On Windows, a program running as you can also open some of Chrome's and
cerebellum's own background threads, the ones Windows and its libraries start,
and change what they run.

Windows browser-profile re-approval relies on the local saved consent card and
pending preview. A program running as you, including in another logon session
of your account, can change both files. The preview digest detects a mismatch
between the files; it does not authenticate them against your own account,
which can already rewrite the profile registry. The permission checks are a
boundary between accounts, not between logon sessions of the same account.

### Mouse takeover on Linux (X11)

When you approve a takeover click, drag or scroll on an X11 desktop, two limits
come from X11 itself:

- If another program has grabbed the mouse, a click can reach that program
  instead of the app. Cerebellum usually reports the result as unknown, but it
  can't detect this every time. While Cerebellum waits for a delayed release,
  another program running as you could send a release that looks like
  Cerebellum's. Cerebellum then keeps watching input, but still reports the
  result as unknown.
- Cerebellum tries to place a small window under the pointer so a button
  release can't land on the wrong window. If it can't, it still tries to send
  the release, without that window and without holding the display, so another
  program can redirect it. If cerebellum sees that the mouse it pressed with
  has changed, it doesn't send the release at all. In these cases a button can
  stay held, and cerebellum reports the result as unknown.

After an unknown result, the Fonso is told to read the screen again before it
retries.

### Typing on Linux (X11)

Before each key, cerebellum checks that the field is not a password or payment
field, that no other program holds the keyboard, and that the key is headed for
the app. Once it sees you typing or clicking yourself, it presses no further
keys; input that arrives in the moment between its last check and a key can
still miss that check. These limits remain:

- **A field that changes without telling anyone.** If an app turns its focused
  field into a password or payment field in the few milliseconds before a key,
  without announcing it, the key goes in.
- **A change announced too late.** If an app announces such a change after
  cerebellum's last check and before the key is sent, the key goes in. On test
  machines this window lasted well under a millisecond.
- **Another program's hidden keyboard grab.** A program running as you can set
  up a keyboard grab that a key you press yourself switches on. If that happens
  in the moment between cerebellum's last check and the Fonso's key, usually
  under 2 milliseconds (at most about 46 ms on test machines), that program can
  take the key.
- **Programs listening to keys.** X11 lets any program on your desktop ask to
  receive the keys sent to another app's window. Such a program can receive or
  take the Fonso's keystrokes, and cerebellum can't detect it. This is the same
  reach any X11 program already has over the keys you type yourself.
- **Switching your window back after a late switch.** If the window manager
  brings the app forward after cerebellum has given up waiting, cerebellum
  watches for a short time and asks once to switch your window back, only when
  its checks show you haven't typed or clicked since and your window is still
  there. The window manager can refuse, and the watch can end without asking.
  Its checks can miss a program running as you that moves the keyboard to a
  third window directly, without going through the window manager. Such a
  program could type into your apps anyway.
- **Releasing keys after a stop.** When cerebellum stops partway through
  typing, it tries to release every key the action may have pressed, even if
  another window now has the keyboard, because a key left held down would be
  worse. A key release doesn't type a character, but it may still reach that
  other window, and cerebellum can't always confirm that every key is up. Keys
  it knows it never pressed are not released.

This matters because a Fonso's own shell commands run as you. On Windows and
Linux, treat anything a Fonso can run as able to reach the sign-ins in its own
browser. The real boundary is running those commands in a sandbox, which
CortexKit is building.

## Installing

Cerebellum is installed with the CortexKit service by `ck setup`. It needs a
Chrome-family browser installed, and the Alfonso apps to answer approval
cards. To let Fonsos use your own Chrome, also install the CortexKit Chrome
extension.

## Building

    git clone https://github.com/cortexkit/cerebellum.git
    cd cerebellum && cargo build --locked

Dependencies come from crates.io at exact versions; no other checkout is
needed. Desktop control is advertised only by builds that carry the security
review stamps that `scripts/release-build.sh` adds at compile time, so a plain
development build offers the browser tools only.

For a Windows release, run the launcher in `scripts/release/clean-env.sh` only
from a trusted native environment. Trust `PATH`, `HOME`, Program Files
(including `ProgramFiles(x86)`), ProgramData and the installed Windows SDK
roots. The launcher drops Visual Studio developer-prompt markers and native
library, header and SDK overrides so Rust can discover the installed MSVC
linker and SDK instead of taking the first `link.exe` on Git Bash's `PATH`.

## Layout

    crates/cerebellum            module binary: wire loop, both tools, browser control
    crates/cerebellum-core       shared pieces: identity, approvals, health, journal storage
    crates/cerebellum-computer   desktop control, independent of the operating system
    crates/cerebellum-ability    read-only calendar, contacts and mail readers (in development)
    crates/cerebellum-macos      macOS system calls
    crates/cerebellum-linux      Linux system calls
    crates/cerebellum-windows    Windows system calls
    crates/cerebellum-bridge-protocol  messages between the Alfonso extension and the module
    crates/cerebellum-native-host  bridge between the Alfonso extension and the module
    extension/                   the Alfonso extension for Chrome

## Security

Please report vulnerabilities privately, as [SECURITY.md](SECURITY.md) describes.

## Contributing

Open an issue first (`bug` or `design discussion`) and wait for a go before
sending a pull request. Details in [CONTRIBUTING.md](CONTRIBUTING.md).

## License

MIT. See [LICENSE](LICENSE).
