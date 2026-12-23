## Changes

These operations work only if the person also allows changes for Calendar in
your settings in Alfonso. Being allowed to read isn't enough.

### `tools.calendar.events_create` (action `events.create`)
Input: `calendar` (a calendar id) and `fields`: `title` (required), `notes`,
`location`, and either `start_ms` and `end_ms` or, for an all-day event,
`start_date` and `end_date` (`YYYY-MM-DD`; `end_date` is the day after the last
day).

### `tools.calendar.events_edit` (action `events.edit`)
Input: `calendar`, `id`, `revision` and `fields` with only the members to
change. `null` clears `notes` or `location`. To change the time, give both ends
in the event's own kind: an all-day event can't get clock times, nor the other
way round.
An event's `id` can change when its time changes. From then on, use the `id`
from the reply.

### `tools.calendar.events_delete` (action `events.delete`)
Input: `calendar`, `id` and `revision`.

### Read first
Read an event with `events.list` or `events.get` before you edit or delete it,
and pass the `calendar`, `id` and `revision` from that reply. A read from before
the person allowed changes doesn't count. If the event's `truncated` isn't
empty, read it with `events.get`. An event without a `revision`, or one that is
still cut there, can't be changed here: the person has to change it in the app.

### What asks the person
Every change asks the person first, unless they chose to always allow this kind
of change in this one calendar. Deleting an event always asks, and so does every
change to an event with invitees, who may be notified.

### Only in the app
`item_recurring` (the event repeats), `not_organizer` (someone else organizes
it, or that isn't known), `kind_mismatch` (the new time is of the other kind, or
it is a birthday or in a subscribed calendar) and `item_unverifiable` (something
about it can't be checked): nothing was changed, and it can't be done here. Tell
the person to make the change in the app.
