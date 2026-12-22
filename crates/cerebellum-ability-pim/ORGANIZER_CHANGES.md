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

Smaller limits that follow from the frameworks:

- A due time is written with this computer's time zone. When a clock change
  repeats an hour, a due time in the second of the two equal hours can't be
  written that way, so the helper refuses it (`not_saved`) before saving.
- EventKit reports a location typed as plain text as a structured location too.
  Only one with coordinates counts as a map place.
