# Reminders (namespace `reminders`)

Reads the person's reminder lists and reminders. It can't change anything.
You only see the lists the person picked when they turned Reminders on for
you; reminders in other lists never appear.

Call it from a codemode program. `tools.reminders.<operation>` sends
`ability_use` with ability `@cortexkit/ability-reminders` and the action in
brackets, and returns the result object directly.

## Operations

### `tools.reminders.lists_list` (action `lists.list`)
Input: `cursor` (string, optional), `limit` (integer 1-200, default 100).
Output: `items`, and `next_cursor` when there are more.
Each item: `id`, `title` (string or null), `truncated`.

### `tools.reminders.reminders_list` (action `reminders.list`)
Input: `include_completed` (boolean, default false), `cursor`, `limit`
(1-200, default 100). It reads every picked list.
Output: `items`, `next_cursor` when there are more, and `omitted`.
`omitted` counts reminders in the lists that couldn't be read. It's there only
when at least one was left out. Then say so in your answer.
Each item: `id`, `list` (list id), `title`, `notes`, `due_ms` (Unix time in
milliseconds), `completed`, `completed_ms`, `truncated`. Every member except
`id`, `list` and `truncated` can be null.

### `tools.reminders.reminders_get` (action `reminders.get`)
Input: `id` (required, a reminder id from `reminders.list`).
Output: `item`, with the same members as a `reminders.list` item.

`truncated` lists the members that were shortened to fit size limits
(`title`, `notes`).

## Paging

A list returns at most `limit` items. If the reply has `next_cursor`, call the
same operation again with the same input plus `cursor: next_cursor`. Stop when
`next_cursor` is absent.

## Example

```js
const open = [];
let cursor;
do {
  const r = await tools.reminders.reminders_list({ cursor });
  open.push(...r.items);
  cursor = r.next_cursor;
} while (cursor);
return open.filter(x => x.due_ms !== null && x.due_ms < Date.now())
  .map(x => ({ title: x.title, due: x.due_ms }));
```

Return only what you need: the program's return value is all you see.

## Errors

A failed call throws; `e.code` says why.

- `ability_grant_required` or `ability_off`: Reminders is not on for you. Ask
  the person to turn it on in your settings in Alfonso.
- `ability_out_of_reach`: the person picked no lists.
- `ability_item_not_found`: the reminder doesn't exist or is in a list the
  person didn't pick. Use ids from list results.
- `ability_scope_stale`: a picked list was deleted. Ask the person to update
  their picks.
- `ability_input_invalid` or `ability_args_invalid`: fix the input.
- `ability_source_failed`, `ability_source_timeout`: the reminders app could
  not answer. Try again later.
