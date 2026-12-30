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

A grant that gives nothing asks for no confirmation, for every ability. That is
one for which the saved grant covers the current version with the same
`reach_digest` and already allows every pick, and which doesn't turn on changes
(see `../ability-changes-v1/`). A batch asks for none only if every item is such
a grant. A saved "All chats" allows every address, but no address allows "All
chats". Such a grant doesn't read the personal stores, so a calendar that is
gone can't block it. The one exception is going from "All chats" to addresses:
only the current list says which addresses the option IDs name. If Messages
can't be read then, the grant is refused with `ability_store_unavailable`;
`revoke` still works.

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
never carry it. The host review key is a compile-time switch, set in every
release. Without it, installed (catalog) abilities are refused; built-in
readers are unaffected. `list.unavailable` is recorded on Linux with the key
set (`reach_unenforceable` only occurs on Linux, and `ability_host_unavailable`
would mask the other codes when the key is unset); `list.unavailable-host` is
recorded with the key unset.
`get` returns only `state` in its result. The one exception, in both `get` and
`list`, is Mail Drafts: while Apple Mail may still finish a draft or email
handed to it before access was turned off, its row also has
`withdrawal: "unconfirmed"` and a `message` for the person beside
`state: "none"`. See `../apple-mail-v1/withdrawal-list.json`.

Each section in a successful `choices` reply includes `item_noun`, a lowercase
singular noun with no article. Use it to name a list that still needs a choice,
for example, “Choose at least one calendar first.” The Cingulate card's
`card_picks` sections carry the same `item_noun` from the same table, so the
greyed Allow reads “Choose at least one calendar first.” The noun is display
only and is not part of `picks_digest`.

`item_kind` beside it says the same as a word that never changes, so that an app can
have a whole sentence of its own for each kind: `app`, `site`, `mail_command`,
`calendar`, `reminder_list`, `contact_group`, `chat`, `mailbox` or `email_address`.
An app that doesn't know the word uses `item_noun`. Only `choices` replies have it: it
never stands on a card and isn't part of `picks_digest`.

## Optional section and option members

A section or option may carry these members. Each is absent unless it applies,
so a reader that ignores them still works, and `picks_digest` covers them only
when present.

- Section `default` (array of option IDs): preselect these only when the
  grant has no `picks` member for this section's key. An empty list in
  `picks` means nothing is preselected. A section has a `default` only when
  the agent has no saved grant that named its scope; once one did, `picks`
  carries this section explicitly, with exactly the saved picks still
  offered, or an empty list when none are. A saved address is always offered.
- Section `exclusive` (array of option IDs): an option that must be the only
  pick in its own section; picks in other sections don't count. A grant that
  names one together with any other option of that section is refused with
  `invalid_request` and `detail.reason: "exclusive_conflict"`.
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

Labels and details are one line of 1 to 200 bytes, without control characters
or line separators. A name that has them is cleaned; an address that has them
is left out. An address with an invisible or text-direction character is left
out too, because it would look exactly like another address.

The members above appear only in `choices`. The Cingulate turn-on card carries
none of them: a scope with an option covering everything offers only that
option there, with `min` and `max` 1, so the Messages card offers "All chats"
and no address. Its option id is the one `choices` gives, and granting either
saves the same grant, but the two offers have different `picks_digest` values.

## Picks that changed meaning on macOS

On macOS, Messages picks are participant addresses or "All chats"; they were
chats before. A grant saved before that change grants nothing for Messages,
whatever its saved ids are, until the person picks again: `get` and `list`
report `none`, and `choices` returns an explicit empty list for the section in
`picks` and no `default` for it. The option ids of Messages on macOS changed
too, so a pick from an offer made before the change is refused as
`not_offered`. Every other scope, Mail's mailboxes included, keeps its option
ids and its saved grants.

## Messages

Messages offers one section, `conversation` ("Chats it may read"), with
"All chats" first (in `default` and `exclusive`), then one option per participant
address, sorted by name. `label` names the matching Contacts cards and `detail`
shows the address. An address on no card is labelled with itself, and its
`detail` is "No matching contact". If Contacts couldn't be read in full or in time,
an address without a name has no `detail`, because it may be on a card after
all. Two addresses
on one card are separate choices. Saved Contacts card ids (`p:`) must be picked
again; a card never decides which chats are readable. The section is
`searchable` and its `empty` text is "No chats yet.". `management/messages/`
records a `choices` reply with 300 synthetic addresses, a grant of
"All chats" (`grant.all`), a grant of three addresses that replaces it without
a confirmation (`grant.people`), the
`exclusive_conflict` refusal of "All chats" picked with an address, and an
old-reader control: `choices.old-reader` is the same reply without
`default`, `exclusive`, `searchable`, `empty` and `detail`, and
`grant.old-reader` is a grant of two addresses built from it, which succeeds.
`choices.earlier-grant` is the reply when an earlier build saved chats (one
literally named `all`): `picks` holds an explicit empty `conversation` list and
the section has no `default`, so "All chats" is preselected only when no grant
is saved. `grant.earlier-offer` picks "All chats" with its id from before the
change, byte for byte the earlier `grant.all` request, and is refused as
`not_offered`. `choices.saved-gone` is the reply for a current grant of two
addresses that no chat names any more. They still grant, so both are listed, and
`picks` names both. "All chats" is offered but not preselected. When there are
more addresses than the section can hold, the saved ones always stay in it.

The parameter and pick refusals have request and reply files with the same
stem. `missing_ability` gives `ability_unknown` when there was no grant and
`ability_not_installed` when removal clears a saved grant. `retired_method`
gives an `unknown_method` error frame. The other refusal replies reuse the
normal request: `get` with an unauthorized caller, `list` with an unusable
grants store, or `choices` with source or setup problems. For `setup_needed` and
`source_missing` the reply has a `remedy`, a sentence for the person that names
the app to open or install; for `source_missing` there is one per store. All
confirmation
refusals use the normal `grant` request. In particular, `cancelled.reply.json`
records a confirmation withdrawn while `grant` is still live;
`request_cancelled.reply.json` records cancellation of `grant` itself.

`ability-turn-on.json` is the Cingulate card request, not a management call.
`ability_access_changed.json` shows the grant and revoke event notices, with
their message IDs masked. A notice is a hint that can get lost: Cerebellum
doesn't send it again after a full queue, an unreachable bus or a restart. Read
`list` or `get` for the state.
