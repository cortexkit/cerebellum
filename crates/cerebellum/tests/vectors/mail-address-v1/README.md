# Mail to one address v1

What the settings pages, Automations and Agent Coordination get for the ability
`@cortexkit/ability-mail-address`, recorded from Cerebellum's real handlers with
isolated stores and a stand-in for Mail. All addresses and Fonsos (the person's named agents) are made up.

Each `.request.json`, `.confirm.json` and `.reply.json` holds one frame body
without the frame header. The final newline isn't sent. `SHA256SUMS` hashes the
complete files, with that newline.

## Settings

| File | What it shows |
| --- | --- |
| `choices.request` | The request behind all five `choices` replies below. |
| `choices.no-address` | No address is saved. The section has `input`, so it is a text field: at most `max_bytes` bytes, with `hint` below it. |
| `choices.saved` | The saved address, in `picks` and as the only option. |
| `choices.not-running`, `choices.not-permitted` | The same with `source_state`: Mail is closed, or macOS doesn't let Alfonso control it, because the person refused or was never asked. Without `source_state` nothing is known to be wrong. |
| `grant` | A save. `grant.confirm` is what the person confirms; it names the address. |
| `grant.items` | The same in one save with Calendar. |
| `address-invalid` | A name in front of the address. Nobody is asked to confirm. `message` is the text for the person, and the address in it is a fixed example. |
| `address-taken`, `address-taken.items` | Another Fonso has the address, here in another spelling of upper and lower case. `detail.agent_id` says which one. In a save with `items`, `detail` also names the ability, and nothing of that save is made. |
| `get`, `list` | The ability while it is on. `list` is that of a macOS build that doesn't offer Mail Drafts. |

## What Agent Coordination reads

`automations.request` has three replies. `automations.listed` has one row for each
Fonso with a saved address. `automations.none` says that no Fonso has one.
`automations.incomplete` says that it isn't known, here because the saved
permissions can't be read; nothing may be switched off because of it.

## The tool `mail_address_new`

`catalog-row.json` is the tool's row in the reply to `tool.catalog`. The checks
follow each other: each request has the cursor of the reply before it, except
`check.mail-unavailable` and `check.mail-address-off`, which have that of
`check.reset`.

| File | What it shows |
| --- | --- |
| `check.first` | No cursor yet. Mail that is already there is never counted. |
| `check.nothing-new` | A count of 0. |
| `check.two-new` | Two new mails. |
| `check.more` | 51 new mails came. One check counts at most 50 of them, and `more` says that this pass over the inboxes isn't finished. `more` can also come with a count of 0. |
| `check.rest` | The next check goes on from there and finds the last one. |
| `check.reset` | The person chose another address, so the cursor and everything counted with it are of no use any more. |
| `check.skipped` | One new mail, and one that Mail couldn't tell about, so that it was passed over. `skipped` is there only if it is above 0. |
| `check.mail-unavailable` | Mail is closed. The other reasons are `not_permitted` and `timeout`. |
| `check.mail-address-off` | The person turned the ability off. |

`skipped` says how many mails this check couldn't look at. Nobody knows whether
they are new or for this address. Mail may not be asked about such a mail for a
day, so the following checks tell of the same one again; don't add the numbers up. If it
is a new one for this address, `count` includes it once Mail answers, if that is
within 48 hours of the newest mail.

The automation's route doesn't declare that it reads `tool-result/v1`, so each
reply is the result alone. `mail_unavailable`, `mail_restart_needed` and
`mail_address_off` are expected answers, not failures: decide by `outcome`. A route
that declares `tool-result/v1` gets the same object in `structuredContent`, with `isError` and `errorCode` for
these outcomes.

`mail_restart_needed`, with a `message` and no `reason`, says that Mail answers no
program any more until the person quits it and opens it again. Trying again
doesn't help before that. There is no recorded file with this outcome.

A check answers within 10 seconds, waiting for Mail and for other Mail actions
included. If that isn't enough, it answers `mail_unavailable` with the reason
`timeout`. The row's `reply.max_ms` is far longer because it also covers a full
disk queue and a blocked connection.

## The operation `messages.list`

| File | What it shows |
| --- | --- |
| `messages-list.skipped` | One message, and `skipped` for one that Mail couldn't tell about. `skipped` is there only if it is above 0. Each reply counts only the messages that it passed itself, so over all pages of one list the numbers add up. |

## The operation `messages.reply`

`reply.request` is the request behind every reply below: an `ability_use` call
with a `call_key`, which each new reply needs. The same key again gets the first
answer and never sends a second email.

| File | What it shows |
| --- | --- |
| `reply.sent` | The person approved it, and Mail took it. |
| `reply.sent.copy-to-sender` | The same when Mail is set to add a copy for the sender to every message. `result` has `copy_to_sender: true` only if there was one, and `message` says so. `send` and `create_draft` in Mail Drafts say it in the same way; for a draft, `message` ends in "so the draft also names" the address. |
| `reply.uncertain` | Mail got the reply but didn't say whether it sent it. Don't send it again. |
| `reply.recipient-unclear` | The email doesn't name one clear sender. Nobody was asked. |
| `reply.recipient-unsupported` | The same outcome for a clear sender whose address has characters that no email can be sent to from here. Only `message` differs. |
| `reply.sender-unavailable` | No enabled account in Mail lists the saved address. Nobody was asked. |
| `reply.sender-unavailable.draft` | Mail didn't take the address as the sender, which shows only after the person approved the reply. `residual_message` and the end of `message` say that a draft may be left. Any refusal after Mail began the reply has them. |
| `reply.original-changed` | The email changed or was moved while the person looked at the card. |
| `reply.original-answered` | The same outcome for an email that was answered in that time, in Mail or by another reply, although the card didn't say so. Only `message` differs. A new reply gets a card with that note. If nobody can tell any more whether the email was answered, and no note on the card said so, the outcome is the same with a `message` of its own. No file here shows it. |

A reply can also get the refusals of `send` in Mail Drafts (`declined`,
`expired`, `withdrawn`, `cancelled`, `blocked_by_rule`, `consent_unavailable`,
`mail_failed`, `content_mismatch`, `automation_permission_required`,
`mail_restart_needed`, `mail_restarting`, `mail_not_reopened`) and those of
`messages.get` (`mail_not_found`, `mail_unavailable`), in the same form as those
operations give them.

Two refusals are only for replies, and no file here shows them.
`reply_below_original` says that a setting of Mail puts the reply below the
original email, and `reply_not_checked` that Alfonso couldn't see where it stands.
Both have a `message` that says what to do.

While nobody is at the computer, an approved reply restarts a Mail that can make no
more messages for programs. Then `reply.sent` and `reply.uncertain` have a `message`
that says so, or it follows the one they have. `mail_restarting` says that the call's
time ended before Mail was back, and `mail_not_reopened` that Mail was closed and
didn't open again. Nothing was sent then, and `message` says what to do.

`reply.card`, `reply.card.not-proven` and `reply.card.two-notes` are the requests
to Approvals for the card, `consent.request` with its `params`. The preview is
the complete email as it goes out. `facts` is there only if there is something
to say: at most one `Note`, always first, and `Original email` if Mail's setting
adds the original below a reply. `Note` holds every note that applies, its
sentences joined with one space, in this order: "This email was already
answered."; then "Alfonso couldn't check this email. It may be faked or already
answered." (when the headers can't be read or it isn't known whether it was
answered) or, never beside it, "Alfonso can't tell whether this email really
comes from this address." (when the check for the sender didn't pass); then
"This looks like an automatic email. Maybe nobody reads the answer." (only when
the headers can be read). `reply.card` has no notes, `reply.card.not-proven`
only the not-proven sentence, and `reply.card.two-notes` the answered and
not-proven sentences (an email already answered on an account at an unknown
provider). No answer saves a rule. `requester_ref`, a new random name for each
card, and `expires_in_ms`, at most 30 minutes and never longer than the call,
are replaced by fixed values.

## Checking and recording

The ability is compiled out unless the environment variable
`CEREBELLUM_MAIL_ADDRESS_REVIEW_REVISION` is set when the module is built. The
value below turns it on for tests. The recording tests compare every body byte for
byte:

    CEREBELLUM_MAIL_ADDRESS_REVIEW_REVISION=mail-address-ci \
      cargo test --locked -p cerebellum --lib match_the_recorded_samples

To record, also set `CEREBELLUM_RECORD_MAIL_ADDRESS_SAMPLES` to the absolute path
of a folder. The tests then write the files there instead. Copy them here, look
at what changed, and write `SHA256SUMS` again in this folder:

    shasum -a 256 README.md *.json > SHA256SUMS

The checksums are checked in every build, with and without the key.
