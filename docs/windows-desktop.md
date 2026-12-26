# Desktop apps on Windows

This page describes, for technical readers, what Browser and Computer Use checks before a Fonso reads or uses a desktop app on Windows.

**What a Fonso can do.** List and open apps, read an app's contents, press controls and menu items, write into fields, wait, take a picture of an app window, type, send shortcuts, and move and scroll the mouse. Clicking and dragging with the mouse are withheld: it hasn't been measured yet whether a mouse button that is held down is released in every case when the action is interrupted.

**Ordinary rights only.** Desktop actions are off when Browser and Computer Use itself runs as administrator, and a program that runs as administrator can't be used.

**Which program it is.** An approval names the publisher from the program's signature and the program's original file name. An unsigned program is known by its exact bytes. A program whose files other programs running as you can change, or one that runs many apps, such as Python or Java, is approved only until it closes. Script hosts such as `cmd.exe` and PowerShell are refused, also as a changed copy that still states its original name. Windows Terminal and other terminals can be approved for 30 minutes at most.

**App launches** check that the new process belongs to a Windows job (an operating-system group of processes), not that it belongs to Browser and Computer Use's own job. Under CortexKit's supervisor, the module's job forbids child processes from breaking away, so a newly launched app inherits that job.

**Packaged apps.** A Fonso can read, press and fill in Settings, Calculator, Notepad, Terminal and Photos after the person opens them. `open_app` cannot launch packaged apps.

Browser and Computer Use checks the current user's Windows registration. It requires a Store or System signature, a healthy package and a non-development registration. It rejects declared external locations and mutable installation folders. The program must also have been started from inside the registered install folder. That is decided on the names the Windows kernel records, because a program running as the person can redirect a drive letter such as `C:`. A program started by its short DOS name (such as `PROGRA~1`) or in another letter case is refused, and the same check runs again just before an action. These checks do not determine how the person obtained the package or where it stores personal files.

Refusals include `package_not_store_signed`, `package_status_bad`, `package_external_location` (also for a program outside the registered install folder) and `package_files_writable` (a declared mutable folder, as in some Store games). Before each action, the package, application and publisher must still match the approval. A Store update that preserves that identity does not require a new approval.

Protected targets include the Start menu, taskbar, lock screen, sign-in and account prompts (LockApp, the work or school account broker, CloudExperienceHost, the credential dialog, the Windows Security prompt for a password or PIN, and AccountsControl), Windows Hello enrollment, SmartScreen's app-reputation prompt, family safety controls, the assigned-access lock screen, Take a Test, Windows Security on Windows 10 and 11, Phone Link, Search and the touch keyboard host. Approval does not override these exclusions.

**Where text goes.** Before each piece of at most 32 characters, and after every Tab and new line, the focused field is looked up again through Windows UI Automation and must belong to a window of the approved process. A password field is refused, and so is a field that can't be read. An app that names only its window as the focus, or a plain window inside it, gets no text and no key that makes a character, because a password field inside it couldn't be told from any other; other shortcuts are sent. The editor of Notepad++ and of other programs that use Scintilla looks the same to Windows, but never shows a password, so it gets text.

**How text is typed.** Characters that a key of the field's keyboard layout makes alone go out together as real key presses. Each other character, capitals included, goes by itself, and the next one waits until the caret has moved, so the text arrives right however late the app reads its keys. While Caps Lock is on or an input method is switched on for the layout's language, all of the text goes that way. A text with more than 200 characters that the layout doesn't have is refused. In a field that doesn't say where its caret is, nothing can be waited for: there a slow app can still get some of those single characters wrong, and the reply says that the text isn't confirmed.

**Console windows.** Windows counts a console window as one of the program that runs in it. Such a program, for example `ssh.exe`, `wsl.exe` or Git's `bash.exe`, is approved like a terminal: for 30 minutes at most. `cmd.exe` and PowerShell can't be used at all.

**Shortcuts of other programs.** Before a shortcut, and before any key that typed text doesn't consist of, Windows is asked whether another program has registered it. If so, the permission for the app doesn't cover it. Windows can't tell about three kinds: a hot key that a program gave its own window, a program that listens to all keys, and a shortcut registered between the question and the key press. F12 can always read as taken, because Microsoft reserves it for debuggers.

**Keyboard and mouse input.** If another program intercepts a key press or mouse action first, Browser and Computer Use may not see it. That input cannot be relied on to stop a Fonso's action.
