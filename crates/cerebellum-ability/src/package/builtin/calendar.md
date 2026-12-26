# Calendar (namespace `calendar`)

Reads the person's calendars and events. It can't change anything. You only
see the calendars the person picked when they turned Calendar on for you;
events in other calendars never appear.

Call it from a codemode program. `tools.calendar.<operation>` sends
`ability_use` with ability `@cortexkit/ability-calendar` and the action in
brackets, and returns the result object directly.

## Operations

### `tools.calendar.calendars_list` (action `calendars.list`)
Input: `cursor` (string, optional), `limit` (integer 1-200, default 100).
Output: `items`, and `next_cursor` when there are more.
Each item: `id`, `title` (string or null), `truncated`.

### `tools.calendar.events_list` (action `events.list`)
Input: `from_ms` and `to_ms` (required, Unix time in milliseconds; `to_ms`
must be after `from_ms` and at most 92 days later), `cursor`, `limit`
(1-200, default 100).
Output: `items`, `next_cursor` when there are more, and `omitted`.
`omitted` counts events in the calendar that couldn't be read. It's there only
when at least one was left out. Then say so in your answer, and don't call a
time free because of this list.
Each item: `id`, `calendar` (calendar id), `title`, `start_ms`, `end_ms`,
`all_day`, `start_date` and `end_date` (`YYYY-MM-DD` for all-day events),
`location`, `notes`, `recurring`, `truncated`. Every member except `id`,
`calendar` and `truncated` can be null.

### `tools.calendar.events_get` (action `events.get`)
Input: `id` (required, an event id from `events.list`).
Output: `item`, with the same members as an `events.list` item.

`truncated` lists the members that were shortened to fit size limits
(`title`, `location`, `notes`).

## Paging

A list returns at most `limit` items. If the reply has `next_cursor`, call the
same operation again with the same input plus `cursor: next_cursor`. Stop when
`next_cursor` is absent.

## Example

```js
const day = Date.parse("2026-12-15T00:00:00Z");
const events = [];
let cursor;
do {
  const r = await tools.calendar.events_list({ from_ms: day, to_ms: day + 86400000, cursor });
  events.push(...r.items);
  cursor = r.next_cursor;
} while (cursor);
return events.map(e => ({ title: e.title, start: e.start_ms, end: e.end_ms }));
```

Return only what you need: the program's return value is all you see.

## Errors

A failed call throws; `e.code` says why.

- `ability_grant_required` or `ability_off`: Calendar is not on for you. Ask
  the person to turn it on in your settings in Alfonso.
- `ability_out_of_reach`: the person picked no calendars.
- `ability_item_not_found`: the event doesn't exist or is in a calendar the
  person didn't pick. Use ids from list results.
- `ability_scope_stale`: a picked calendar was deleted. Ask the person to
  update their picks.
- `ability_input_invalid` or `ability_args_invalid`: fix the input, for
  example a window longer than 92 days.
- `ability_source_failed`, `ability_source_timeout`: the calendar app could
  not answer. Try again later.
