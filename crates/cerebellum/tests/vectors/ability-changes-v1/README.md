# Changes to Calendar, Contacts and Reminders

Requests and replies of `ability_access.list`, `ability_access.grant`,
`permissions.list` and `permissions.revoke` on a computer where a Fonso can be
allowed to change items in Calendar, Contacts and Reminders, the approval cards
for such changes and the replies to the Fonso. They are recorded from
Cerebellum's real handlers against isolated test stores. No Calendar, Contacts
or Reminders data is involved; every item in the samples is made up.

Each file is an array of samples. `case` says what the sample shows; it is not
sent. In the settings and Permissions files, `request` and `reply` are the frame
bodies. A `confirmation` is the text
the person was asked to confirm before the reply. A save without it asked
nobody: it was refused before the question, or it only takes something away. The
product owner approved the text for people on 31 December 2026.

## `settings-list.json`

`ability_access.list`, without the rows of other abilities.

`changes` is absent when this computer can't change items of the ability, false
when changes are off and true when they are on. Without a grant it is false.
Don't take support from `operations`: the unsupported sample lists the change
operations too, because its build has them but the computer can't keep the
permission.

## `settings-save.json`

`ability_access.grant`. `changes` says whether the Fonso may also make changes.
When it is absent, the save is for reading only.

- A saved reply says in `changes` what holds now. In the last sample `true` was
  asked for, but only the access could be saved, so the reply says `false`.
- A save that gives nothing asks for no confirmation: it turns changes off or
  leaves them as they are, and picks nothing that isn't already saved. The same
  holds for a batch in which every item is such a save. If one item isn't, the
  person confirms the text for the whole batch. The person is also asked if the
  saved permissions to make changes can't be read.
- An older client doesn't send `changes`. While changes are on, its save is
  refused with `ability_changes_required`, and nothing changes. Choosing again
  doesn't help: the app has to be updated. In a batch, `detail.ability` names
  the ability.
- `save_unconfirmed` means that the result isn't known. Read the list again.

## `permissions.json`

A standing approval for one kind of change in one place is a row with
`scope: "ability_change"`. Its id starts with `change-rule-`; the samples use a
fixed one. `subject_label` names the action, and `scope_label` only the place
with its account.

- When the approvals can't be read, the list still has every other permission
  and `incomplete: true`. None of the missing approvals is in
  force. The member is absent in every other list.
- A removal then turns off changes and standing approvals for every Fonso on
  that computer. The reply is `revoked` with a `message` that says so.
  Show that message instead of your own sentence about the removal.
- `save_unconfirmed` means that the approval is removed, but a change it allowed
  is still running or ended with an unknown result. The row stays in the list
  until that change has ended, though it allows nothing.
- If nothing could be saved durably, the reply is the error
  `permissions_unavailable`.

## `change-cards.json`

`consent.request`, the call that files an approval card with Approvals, complete
as it is sent. Two members differ from one card to the next, so the samples use
fixed values: `requester_ref` is a random id, and `expires_in_ms` is the time
left for the answer, capped at ten minutes (600,000 ms).

- `prompt` asks only whether to make the named change. `transient_preview.text`
  starts with `Computer:` and shows the complete change. Only that text may hold
  anything from the person's items. Approvals keeps it in memory only.
- `once` allows this one change. `always` is offered only when a standing
  approval may cover the change: never for a deletion, an event with invitees or
  a contact in more than one group, and not in a place whose name and account
  also belong to another place.
- `always` also needs Approvals to advertise `option-presence/v1`. Only that
  option carries `require_presence: true`, and only a record with
  `answered_choice_id: "always"` and `presence: "verified"` can approve it.
  When offered, the explanation of “Always allow” is a paragraph at the end of
  the preview, after the time zone if shown. An allowing record must name the
  digest of the complete preview that was filed.
- An event with invitees can only be edited or deleted. A Fonso can't invite
  anybody, so a new event never has invitees.
- The last sample is close to the limit of 81,920 bytes for the text, including
  the “Always allow” paragraph if offered. A longer text is refused before
  anybody is asked.

## `note-cards.json`

The same call for changes to Apple Notes, on macOS only: one card for each kind
of change, and one for a note that others can see. `always` is offered for a
new note, an addition and a replacement, in that one folder. A deletion never
offers it, and neither does a folder or note that is shared or whose sharing
isn't known. The added text contains a quotation mark and a line that looks like
a line of the card: it stays inside the quotation marks, with its lines indented.

## `change-replies.json`

What the Fonso gets. `request` holds the arguments of the ability call, and
`reply` is the frame body.

- A reply with `outcome` is a refusal: nothing was changed.
- `uncertain` means that the change may have been saved.
- A standing approval is saved only after its change was made. In the second and
  third sample the change was made, but the approval wasn't saved, or that isn't
  confirmed. The `message` says so.

## Recording

Record in a macOS build with both `CEREBELLUM_ORGANIZER_CHANGES_REVIEW_REVISION`
and `CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION` set, because only that
build lists the change operations. Point `CEREBELLUM_ORGANIZER_RECORDING_OUTPUT`
at an existing directory (absolute path) and run these tests. The cards name a
computer called "Studio" in London, whichever machine records or compares them.

```sh
cargo test --locked -p cerebellum --lib match_the_recorded_samples
```

`note-cards.json` is only recorded and compared in a build that also has
`CEREBELLUM_NOTES_REVIEW_REVISION` set.

Copy the JSON files here and run `shasum -a 256 README.md *.json > SHA256SUMS`
in this directory. Without the variable the tests compare the replies with these
files. Other builds compare everything except `operations`.
