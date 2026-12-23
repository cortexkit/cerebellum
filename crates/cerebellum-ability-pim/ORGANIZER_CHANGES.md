# Changing Calendar, Reminders and Contacts items: stated limits

A keyed PIM helper can make one approved change per `apply` request
(`src/inspect/apply.rs`). It reads every approved fact again in a new framework
store, changes the object those facts came from, saves it once, and compares
the result with a reading from another new store. Two limits remain.

1. **No compare-and-save.** EventKit and Contacts offer no way to save an item
   only if it is still in the state that was read. Another program can still
   change the item between the helper's fetch and its save. For Contacts, the
   last save wins.
2. **Synced accounts are unverified.** Automated tests never open a real store.
   The desk driver, a program a person starts by hand to try real saves, uses
   only a local source that syncs with nothing. What iCloud, Google or Exchange
   accounts do to a saved item stays unverified, including alerts they add. A
   passing desk run is no proof for them.

## The desk driver

`scripts/desk-build-abilities.sh` builds the driver and a desk helper that can
make changes when `CK_DESK_ORGANIZER_CHANGES=1` is set. Only the Mac's owner
runs it, at a terminal:
`CK_DESK_PROBE_APPROVED=1 macos_abilities_desk_check changes`, or with
`calendar`, `reminders` or `contacts` for one of them. No test, script or CI job
runs it.

- It creates one calendar, one list and one group in an account that syncs with
  nothing, and stops before creating anything if there is no such account.
- The desk helper refuses to change anything outside the places and items that
  the same process created (`src/desk.rs`). Neither program accepts the id of
  something to change or remove.
- It prints the name of each place before it saves it, and each id right after.
  At the end it removes what it created. A place that also holds something else
  stays. If a helper crashed or its answer was uncertain, a new helper knows
  nothing about the old one's items, so the driver prints `NOT REMOVED` with
  the name and the ids, and the owner deletes them by hand.

## Smaller limits

These follow from the frameworks:

- A due time is written with this computer's time zone. When a clock change
  repeats an hour, a due time in the second of the two equal hours can't be
  written that way, so the helper refuses it (`not_saved`) before saving.
- EventKit reports a location typed as plain text as a structured location too.
  Only one with coordinates counts as a map place.
