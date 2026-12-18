# Browser and Computer Use settings

Each heading is a setting's key path. The Settings page shows one sentence per setting; this page explains each one in full.

## `/computer_use/app_use`

Choose whether your Fonso, your AI partner in Alfonso, works in apps in the background or brings them to the front. Bringing apps to the front needs your confirmation.

## `/browser/mode`

Choose **Automatic** to find and verify Google Chrome Stable when an agent needs its own browser, or **Off** to turn that browser off. Changes take effect after Browser and Computer Use restarts. The default is Off: an existing installation without an explicit mode switches to Off on its first restart after upgrade. New installations are set to Automatic by setup. This setting does not affect the Chrome tabs you hand to agents.

Only Stable is supported. A Beta-only or Unstable-only installation reports `not_installed` only if all Stable locations and records were checked and confirmed absent. If a Stable source is unreadable, the status is `unverified` even if Beta or Unstable is present.

## `/browser/executable_path`

Hidden compatibility key. It is still validated in existing settings files but does not choose or enable the Fonso browser.

## `/browser/expected_identity`

Hidden compatibility key. It is still validated in existing settings files but does not determine which browser is trusted.

## `/browser/expected_identity/windows_publisher`

Hidden compatibility key in Windows builds that record a completed security review for the Fonso browser. It is retained for settings validation only.

## `/browser/termination_grace_period_ms`

How long, in milliseconds, the browser gets to close by itself. A shorter time can force it closed before it saves its profile.

## `/browser/navigation_settle_deadline_ms`

How long, in milliseconds, a page may take to finish loading. It must be longer than the page's quiet period, or no page counts as loaded.
