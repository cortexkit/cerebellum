## Changes

These operations work only if the person also allows changes for Reminders in
your settings in Alfonso. Being allowed to read isn't enough.

### `tools.reminders.reminders_create` (action `reminders.create`)
Input: `list` (a list id) and `fields`: `title` (required), `notes`, `due_ms`.
A new reminder gets no alert, even if it has a due time.

### `tools.reminders.reminders_edit` (action `reminders.edit`)
Input: `list`, `id`, `revision` and `fields` with only the members to change.
`null` clears `notes` or `due_ms`. An alert at exactly the old due time moves
with it, or is removed when you clear it.

### `tools.reminders.reminders_complete` (action `reminders.complete`), `tools.reminders.reminders_reopen` (action `reminders.reopen`), `tools.reminders.reminders_delete` (action `reminders.delete`)
Input: `list`, `id` and `revision`.

### Read first
Read a reminder with `reminders.list` or `reminders.get` before you change it,
and pass the `list`, `id` and `revision` from that reply. A read from before the
person allowed changes doesn't count. If the reminder's `truncated` isn't empty,
read it with `reminders.get`. A reminder without a `revision`, or one that is
still cut there, can't be changed here: the person has to change it in the app.

### What asks the person
Every change asks the person first, unless they chose to always allow this kind
of change in this one list. Deleting a reminder always asks.

### Only in the app
`item_recurring` (the reminder repeats), `kind_mismatch` (its due time is only a
date, or has no time zone, so `due_ms` can't change it) and `item_unverifiable`
(something about it can't be checked): nothing was changed, and it can't be done
here. Tell the person to make the change in the app.
