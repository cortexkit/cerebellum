# Notes (namespace `notes`)

Reads notes in the folders of Apple Notes that the person picked when they
turned Notes on for you. It can't change anything. A picked folder doesn't
include the folders below it. Locked notes and notes in Recently Deleted never
appear.

Call it from a codemode program. `tools.notes.<operation>` sends `ability_use`
with ability `@cortexkit/ability-notes` and the action in brackets, and returns
the result object directly.

## Operations

### `tools.notes.folders_list` (action `folders.list`)
Input: `cursor` (string, optional), `limit` (integer 1-200, default 100).
Each item: `id`, `title`, `account`, `shared` (true, false, or null if it isn't
known), `truncated`.

### `tools.notes.notes_list` (action `notes.list`)
Input: `folder` (required, a folder id), `query`, `changed_since_ms` (Unix time
in milliseconds), `cursor`, `limit` (1-200, default 100). `query` looks in
titles and texts, whatever the case and the accents.
Each item: `id`, `folder`, `title`, `created_ms`, `changed_ms`, `shared`,
`truncated`. The note changed last comes first.
`left_out` counts the locked notes of the folder. It's there only when there are
some. Then say so in your answer.

### `tools.notes.notes_get` (action `notes.get`)
Input: `id` (required, a note id from `notes.list`).
Output: `item`, with the members of a `notes.list` item and:
- `text`: the title line first. `text_state` is `ok` or `empty`.
- `ticks`: `read` or `not_read`. With `read`, list items begin with `- `, `1. `,
  `[ ] ` (open) or `[x] ` (ticked). With `not_read`, `text` is plain: it doesn't
  show what is a list or what is ticked, so don't guess. `ticks_reason` says why:
  `notes_in_use`, `screen_locked`, `computer_use_busy`, `not_shown` (try again
  later) or `no_control_permission` (Browser and Computer Use needs the
  Accessibility permission on that Mac).
- `contains`: `table`, `attachment`. In the text, `[table]` stands before its
  cells and `[attachment]` where one is. What's in an attachment can't be read.

`truncated` lists the members that were shortened to fit size limits.

## Paging

If the reply has `next_cursor`, call the same operation again with the same
input plus `cursor: next_cursor`. Stop when `next_cursor` is absent.

## Example

```js
const { items } = await tools.notes.folders_list({});
const home = items.find(f => f.title === "Home");
const found = await tools.notes.notes_list({ folder: home.id, query: "shopping" });
const { item } = await tools.notes.notes_get({ id: found.items[0].id });
return item.text;
```

## Errors

A failed call throws; `e.code` says why.

- `ability_grant_required` or `ability_off`: Notes is not on for you. Ask the
  person to turn it on in your settings in Alfonso.
- `permission_missing`: macOS doesn't let Browser and Computer Use control
  Notes. Ask the person to allow it on that Mac.
- `ability_item_not_found`: the note doesn't exist, is locked, or is in a folder
  the person didn't pick.
- `ability_scope_stale`: a picked folder was deleted. Ask the person to update
  their picks.
- `ability_input_invalid` or `ability_args_invalid`: fix the input.
- `ability_source_failed`, `ability_source_timeout`: Notes could not answer. Try
  again in a few minutes.
