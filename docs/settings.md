# Browser and Computer Use settings

Each heading is a setting's key path. The Settings page shows one sentence per setting; this page explains each one in full.

## `/computer_use/app_use`

Choose whether your Fonso, your AI partner in Alfonso, works in apps in the background or brings them to the front. Bringing apps to the front needs your confirmation.

## `/approvals/website_access`

**Website access per approval** sets what a new approval for a named site offers. It applies to both browsers, but approving a site in one browser doesn't approve it in the other.

- **Ask by level** (`by_level`) offers Browse, Edit or Full site access as needed. Browse covers reading and ordinary clicks. Edit adds typing and changes to form fields.
- **Full site access** (`full_site`, the default) offers all three levels in one approval, even for a request to read a page. It includes lasting changes and submitting forms, including sign-in and payment forms.

A site can save changes when the Fonso clicks or types. These limits apply to the Fonso's actions, not to how the site responds. Using a saved login still needs separate approval.

Open and Balanced select Full site access. Careful and Locked select Ask by level. If you never chose a value, it's Full site access. Until version 0.2.0 it was Ask by level; with Settings protection on, a computer that had CortexKit before keeps that until you change it. Changing this setting grants nothing by itself and doesn't change open cards or existing approvals.

The two `website_approval` settings control the public-sites option, not the level. `/browser/website_approval` controls which choice appears first. `/user_browser/website_approval` controls whether the option appears in your Chrome. It covers only eligible public sites and grants at most Edit, never Full site access.

**Going back to an older version.** Older versions can't tell Browse from permission to type. The first time you approve Browse with Always allow, in either browser, the saved permissions change to a format that older versions refuse. They then show no website or app permissions instead of misreading them. That stays so even after you revoke the Browse approval. Until then, an older version can still read your saved permissions.

## `/browser/mode`

Choose **Automatic** to find and verify Google Chrome Stable when a Fonso needs its own browser, or **Off** to turn that browser off. Changes take effect after Browser and Computer Use restarts. The default is Off: an existing installation without an explicit mode switches to Off on its first restart after upgrade. New installations are set to Automatic by setup. This setting does not affect the Chrome tabs you hand to Fonsos.

Only Stable is supported. A Beta-only or Unstable-only installation reports `not_installed` only if all Stable locations and records were checked and confirmed absent. If a Stable source is unreadable, the status is `unverified` even if Beta or Unstable is present.

## `/browser/executable_path`

Hidden compatibility key. It is still validated in existing settings files but does not choose or enable the Fonso browser.

## `/browser/expected_identity`

Hidden compatibility key. It is still validated in existing settings files but does not determine which browser is trusted.

## `/browser/expected_identity/windows_publisher`

Hidden compatibility key on Windows. It is still validated in existing settings files and has no effect.

## `/browser/termination_grace_period_ms`

Hidden former setting. The browser now always gets 5 seconds to close by itself. Existing settings files that still set it load, and its value is ignored.

## `/browser/navigation_settle_deadline_ms`

Hidden former setting. A page now always gets up to 10 seconds to finish loading. Existing settings files that still set it load, and its value is ignored.
