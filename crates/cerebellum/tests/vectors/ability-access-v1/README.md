# Ability access v1

The desktop and phone raise their call timeouts to **at least 300 seconds**
for `ability_access.choices` and `ability_access.grant`. Choices may wait for
source setup and complete listings. A grant may wait up to 290 seconds for the
operator's computer check.

## Management calls

In `management/`, the `.request.json` and `.reply.json` files contain exact
frame bodies, without the frame header. The final newline is not sent on the
wire. `SHA256SUMS` hashes the complete files, including their final newline.

| Request | Successful replies |
| --- | --- |
| `choices` | `choices.ungranted` has no `picks`; `choices.granted` returns the saved pick. `choices.calendar-disappeared` has `picks: {}` because the only picked calendar is gone, even though another calendar still lists. |
| `grant` | `grant` confirms the choice and returns `granted`. Submit the `reach_digest` and option ID from `choices` without modifying them. |
| `get` | `get.none` before grant and after revoke; `get.granted` after grant. |
| `list` | `list.granted` shows a durable calendar grant; `list.none` shows the same abilities without any covering grant. `list.unavailable` shows four catalog-installed rows that cannot be used, one per `unavailable` code (`ability_changed`, `ability_version_revoked`, `platform_unlisted`, `reach_unenforceable`); `list.unavailable-host` shows a catalog-installed row with `ability_host_unavailable`. Both reuse the `list` request. The revoked row keeps its covering grant, so a row can read `granted` and `unavailable` at once. |
| `revoke` | `revoke` returns `none`. |
| `guides` | `guides` returns one row per ability turned on for the agent, sorted by ability name. A built-in row carries `guide: {text}`; an installed row carries `guide: {path, sha256}`, naming the guide file in its catalog archive. |

Each `list` row also carries `operations`, the exact `action` strings
`ability_use` takes, and `namespace`, the short name codemode calls the
ability by (`tools.<namespace>.<operation>`, with each `.` in the action
written as `_`). An installed package published without a namespace has no
`namespace` member. Cerebellum lists every declared namespace as is, clashes
included; codemode settles clashes when a program starts.

Automations may call `list` from a flow route for the agent whose ID the daemon
stamped on that route (`list.automation`). A codemode program may call `list`
for the agent of its linked head, provided that head qualifies for
`ability_use` (`list.codemode`). Both samples show a Fonso with the built-in
Calendar and the installed `@acme/ability-planner` turned on. The planner declares
`calendar`, the same as the built-in, and `@acme/ability-browser-notes`
declares `browser_use`, the name of a tool. `list.foreign-agent` shows a run
asking for another agent: it gets `operator_authority_required`, which
Automations treats as no abilities. A run may call no other `ability_access`
method, including `guides`. The `guides` sample is an operator read for the same
Fonso. These samples use the Linux built-ins and configure the host review
key, so the installed rows are not marked `ability_host_unavailable`.

Each `list` row and successful `choices` reply includes the ability's manifest
`title`, exactly as it appears in `target.label` on the confirmation card shown
when turning on the ability. Both also include the package `version` and an
`acts` boolean that is true if any operation can act. `list` reports package
and grant information without reading personal stores or checking setup.
`unavailable` appears only on catalog-installed ability rows; built-in rows
never carry it. The host review key is a compile-time switch that a release
build sets only after a security review of the code that runs installed
abilities. Without it, installed (catalog) abilities are refused; built-in
readers are unaffected. `list.unavailable` is recorded on Linux with the key
set (`reach_unenforceable` only occurs on Linux, and `ability_host_unavailable`
would mask the other codes when the key is unset); `list.unavailable-host` is
recorded with the key unset.
`get` still returns only `state` in its result.

Each section in a successful `choices` reply includes `item_noun`, a lowercase
singular noun with no article. Use it to name a list that still needs a choice,
for example, “Choose at least one calendar first.” The Cingulate card's
`card_picks` sections carry the same `item_noun` from the same table, so the
greyed Allow reads “Choose at least one calendar first.” The noun is display
only and is not part of `picks_digest`.

### Mail accounts on macOS (`management/mail/`)

On macOS the built-in Mail ability offers accounts, not mailboxes: the
section keeps key `mailbox` but its label is "Accounts it may read" and its
`item_noun` is `account`. These samples are synthetic: two accounts both
named "Gmail".

| File | Shows |
| --- | --- |
| `choices.request` | The `choices` request for `@cortexkit/ability-mail`. |
| `choices.same-name.reply` | The Mail reader puts each address in the label when names match. Both accounts remain identifiable even when a client ignores `detail`. |
| `choices.reply` | Compatibility control: a source sends the address in `detail` only. The generic picker adds numbered suffixes to duplicate labels. |
| `choices.no-detail.reply` | Control: the same offer from a source that sends no `detail`. Options are otherwise identical, ids included. |
| `grant.request` | A client that ignores `detail` picks the second option from the control reply. |
| `grant.reply` | The current handler, whose source sends `detail`, grants that pick. |
| `choices.granted.reply` | The saved pick is the same account (the second option). |
| `choices.earlier-grant.reply` | A grant saved by an earlier macOS build, which picked mailboxes, grants nothing and must be picked again: `picks` holds an explicit empty `mailbox` list, even though its saved id equals the first account's id. `get` and `list` report `none` for it. |
| `grant.earlier-offer.request` | A pick from an offer made before Mail picked accounts: byte for byte the earlier `grant.request`. |
| `grant.earlier-offer.reply` | That option id is no longer offered (`not_offered`), so a stale pick never selects an account. |

`detail` is an optional option member. It is present only when the source
names one, and option ids and `reach_digest` don't depend on it, so a client
that ignores it can still grant. Like `item_noun`, it rides on the card's
`card_picks` options, but unlike `item_noun` it is part of `picks_digest`,
because it is shown with the option.

## Optional section and option members

A section or option may carry these members. Each is absent unless it applies,
so a reader that ignores them still works, and `picks_digest` covers them only
when present.

- Section `default` (array of option IDs): preselect these only when the
  grant has no `picks` member for this section's key. An empty list in
  `picks` means nothing is preselected. A section has a `default` only when
  the agent has no saved grant that named its scope; once one did, `picks`
  carries this section explicitly, with exactly the saved picks still
  offered, or an empty list when none are.
- Section `exclusive` (array of option IDs): an option that must be the only
  pick in its own section; picks in other sections don't count. A grant or a
  turn-on card answer that names one together with any other option of that
  section is refused with `invalid_request` and
  `detail.reason: "exclusive_conflict"` (the card's refusal is
  `consent_denied` with the same reason).
- Section `searchable: true`: the section can be long; filter `options`
  locally by `label` and `detail`.
- Section `empty` (string): show it when `options` has no person entries, for
  Messages "No chats yet."
- Option `detail` (string): a second line under the label.

`options` are in display order. A section never offers more than 1,000
options. A store section's `max` is at most 64, the most ids one grant binds
for a store, even when it lists more options; a grant or card answer picking
more is refused with `detail.reason: "too_many_picks"`. App and site
sections ask for up to all their options.

## Picks that changed meaning on macOS

On macOS, Mail picks are accounts (they were mailboxes) and Messages picks are
participant addresses or "All chats" (they were chats). A grant saved before those scope changes
grants nothing for the changed scope, whatever its saved ids are, until the
person picks again: `get` and `list` report `none`, `choices` returns an
explicit empty list for that section in `picks` and no `default` for it, and
the turn-on card preselects nothing there. The option ids of these two scopes
on macOS changed too, so a pick from an offer made before the change is
refused as `not_offered`. Other scopes, other platforms and Outlook Mail on
Windows keep their option ids.

## Messages

Messages offers one section, `conversation` ("Chats it may read"), with
"All chats" first (in `default` and `exclusive`), then one option per participant
address, sorted by name. `label` names the matching Contacts cards and `detail`
shows the address. An address on no card is labelled with itself. Two addresses
on one card are separate choices. Saved Contacts card ids (`p:`) must be picked
again; a card never decides which chats are readable. The section is
`searchable` and its `empty` text is "No chats yet.". `management/messages/`
records a `choices` reply with 300 synthetic addresses, a grant of
"All chats" (`grant.all`), a grant of three addresses (`grant.people`), the
`exclusive_conflict` refusal of "All chats" picked with an address, and an
old-reader control: `choices.old-reader` is the same reply without
`default`, `exclusive`, `searchable`, `empty` and `detail`, and
`grant.old-reader` is a grant of two addresses built from it, which succeeds.
`choices.earlier-grant` is the reply when an earlier build saved chats (one
literally named `all`): `picks` holds an explicit empty `conversation` list and
the section has no `default`, so "All chats" is preselected only when no grant
is saved. `grant.earlier-offer` picks "All chats" with its id from before the
change, byte for byte the earlier `grant.all` request, and is refused as
`not_offered`. `choices.saved-gone` is the reply for a current grant whose
saved addresses are no longer listed: `picks` holds an explicit empty
`conversation` list, and "All chats" is offered but not preselected.

The parameter and pick refusals have request and reply files with the same
stem. `missing_ability` gives `ability_unknown` when there was no grant and
`ability_not_installed` when removal clears a saved grant. `retired_method`
gives an `unknown_method` error frame. The other refusal replies reuse the
normal request: `get` with an unauthorized caller, `list` with an unusable
grants store, or `choices` with source or setup problems. All confirmation
refusals use the normal `grant` request. In particular, `cancelled.reply.json`
records a confirmation withdrawn while `grant` is still live;
`request_cancelled.reply.json` records cancellation of `grant` itself.

`ability-turn-on.json` is the Cingulate card request, not a management call.
`ability_access_changed.json` shows the grant and revoke event notices, with
their message IDs masked.
