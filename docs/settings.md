# Browser and Computer Use settings

Each heading is a setting's key path. The Settings page shows one sentence per setting; this page explains each one in full.

## `/computer_use/app_use`

Whether a Fonso, your AI partner in Alfonso, works in apps from the background or brings them to the front. Bringing apps to the front needs your confirmation on this computer.

## `/browser/executable_path`

Full path to the browser program the Fonso uses. Leave it empty to turn the Fonso's own browser off. On macOS and Linux, a path also needs the expected identity (`/browser/expected_identity`). On Windows, leave it out to search the standard install locations.

## `/browser/expected_identity`

The signature the browser program must carry before the Fonso starts it. Leave it empty when no browser program is set.

## `/browser/termination_grace_period_ms`

How long, in milliseconds, the browser gets to close by itself. A shorter time can force it closed before it saves its profile.

## `/browser/navigation_settle_deadline_ms`

How long, in milliseconds, a page may take to finish loading. It must be longer than the page's quiet period, or no page counts as loaded.
