# Desktop apps on Windows

Desktop control is not enabled in release builds yet. This page describes, for technical readers, what a build that enables it checks.

**App launches** check that the new process belongs to a Windows job (an operating-system group of processes), not that it belongs to Browser and Computer Use's own job. Under CortexKit's supervisor, the module's job forbids child processes from breaking away, so a newly launched app inherits that job.

**Packaged apps.** A Fonso can read, press and fill in Settings, Calculator, Notepad, Terminal and Photos after the person opens them. `open_app` cannot launch packaged apps.

Browser and Computer Use checks the current user's Windows registration. It requires a Store or System signature, a healthy package and a non-development registration. It rejects declared external locations and mutable installation folders. The program must also have been started from inside the registered install folder. That is decided on the names the Windows kernel records, because a program running as the person can redirect a drive letter such as `C:`. A program started by its short DOS name (such as `PROGRA~1`) or in another letter case is refused, and the same check runs again just before an action. These checks do not determine how the person obtained the package or where it stores personal files.

Refusals include `package_not_store_signed`, `package_status_bad`, `package_external_location` (also for a program outside the registered install folder) and `package_files_writable` (a declared mutable folder, as in some Store games). Before each action, the package, application and publisher must still match the approval. A Store update that preserves that identity does not require a new approval.

Protected targets include the Start menu, taskbar, lock screen, sign-in and account prompts (LockApp, the work or school account broker, CloudExperienceHost, the credential dialog, the Windows Security prompt for a password or PIN, and AccountsControl), Windows Hello enrollment, SmartScreen's app-reputation prompt, family safety controls, the assigned-access lock screen, Take a Test, Windows Security on Windows 10 and 11, Phone Link, Search and the touch keyboard host. Approval does not override these exclusions.

**Keyboard and mouse input.** If another program intercepts a key press or mouse action first, Browser and Computer Use may not see it. That input cannot be relied on to stop a Fonso's action.
