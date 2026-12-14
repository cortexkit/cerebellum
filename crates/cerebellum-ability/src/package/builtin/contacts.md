# Contacts (namespace `contacts`)

Reads the person's contacts and contact groups. It can't change anything. You
only see the groups and accounts the person picked when they turned Contacts
on for you; other contacts never appear.

Call it from a codemode program. `tools.contacts.<operation>` sends
`ability_use` with ability `@cortexkit/ability-contacts` and the action in
brackets, and returns the result object directly.

## Operations

### `tools.contacts.groups_list` (action `groups.list`)
Input: `cursor` (string, optional), `limit` (integer 1-200, default 100).
Output: `items`, and `next_cursor` when there are more.
Each item: `id`, `title` (string or null), `kind` (`group` or `account`),
`truncated`.

### `tools.contacts.contacts_list` (action `contacts.list`)
Input: `query` (optional, 1-128 bytes; case-insensitive text matched inside
given name, family name, organization or email address), `cursor`, `limit`
(1-200, default 100).
Output: `items`, `next_cursor` when there are more, and `omitted` (a count of
contacts that could not be read, present only when at least 1).
Each item: `id`, `groups` (group ids), `given_name`, `family_name`,
`organization` (each string or null), `emails` and `phones` (lists of
`{label, value}`, where `label` can be null), `truncated`.

### `tools.contacts.contacts_get` (action `contacts.get`)
Input: `id` (required, a contact id from `contacts.list`).
Output: `item`, with the same members as a `contacts.list` item.

`truncated` lists the members that were shortened to fit size limits
(`given_name`, `family_name`, `organization`, `emails`, `phones`).

## Paging

A list returns at most `limit` items. If the reply has `next_cursor`, call the
same operation again with the same input plus `cursor: next_cursor`. Stop when
`next_cursor` is absent.

## Example

```js
const r = await tools.contacts.contacts_list({ query: "rivera", limit: 20 });
return r.items.map(c => ({
  name: [c.given_name, c.family_name].filter(Boolean).join(" "),
  email: c.emails[0]?.value ?? null,
}));
```

Return only what you need: the program's return value is all you see.

## Errors

A failed call throws; `e.code` says why.

- `ability_grant_required` or `ability_off`: Contacts is not on for you. Ask
  the person to turn it on in your settings in Alfonso.
- `ability_out_of_reach`: the person picked no groups or accounts.
- `ability_item_not_found`: the contact doesn't exist or is outside the
  person's picks. Use ids from list results.
- `ability_scope_stale`: a picked group was deleted. Ask the person to update
  their picks.
- `ability_input_invalid` or `ability_args_invalid`: fix the input.
- `ability_source_failed`, `ability_source_timeout`: the contacts app could
  not answer. Try again later.
