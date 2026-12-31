# Removed calendars and reminder lists in the history

The four `permissions.report_removed` calls that Browser and Computer Use sends
when a person only takes calendars or reminder lists away from a Fonso. Such a
save asks nobody, so `by` has no `verified`. The calendar isn't read either, so
the label counts and holds no names. `id` and `removed_at_ms` are fixed values
in place of the real ones; everything in the samples is made up.

One report never has two rows for the same Fonso and ability.

Record again with the switches for organizer changes and the readers set:

```sh
HISTORY_LABELS_OUTPUT=<absolute path>/reports.json cargo test --locked -p cerebellum --lib removed_calendars_and_reminder_lists
```
