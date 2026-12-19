# Browser and Computer Use settings

Each heading is a setting's key path. The Settings page shows one sentence per setting; this page explains each one in full.

## `/computer_use/app_use`

Choose whether your Fonso, your AI partner in Alfonso, works in apps in the background or brings them to the front. Bringing apps to the front needs your confirmation.

## `/browser/mode`

Choose **Automatic** to find and verify Google Chrome Stable when a Fonso needs its own browser, or **Off** to turn that browser off. Changes take effect after Browser and Computer Use restarts. The default is Off: an existing installation without an explicit mode switches to Off on its first restart after upgrade. New installations are set to Automatic by setup. This setting does not affect the Chrome tabs you hand to Fonsos.

Only Stable is supported. A Beta-only or Unstable-only installation reports `not_installed` only if all Stable locations and records were checked and confirmed absent. If a Stable source is unreadable, the status is `unverified` even if Beta or Unstable is present.

## `/browser/executable_path`

Hidden compatibility key. It is still validated in existing settings files but does not choose or enable the Fonso browser.

## `/browser/expected_identity`

Hidden compatibility key. It is still validated in existing settings files but does not determine which browser is trusted.

## `/browser/expected_identity/windows_publisher`

Hidden compatibility key in Windows builds that record a completed security review for the Fonso browser. It is retained for settings validation only.

## `/browser/termination_grace_period_ms`

Hidden former setting. The browser now always gets 5 seconds to close by itself. Existing settings files that still set it load, and its value is ignored.

## `/browser/navigation_settle_deadline_ms`

Hidden former setting. A page now always gets up to 10 seconds to finish loading. Existing settings files that still set it load, and its value is ignored.
