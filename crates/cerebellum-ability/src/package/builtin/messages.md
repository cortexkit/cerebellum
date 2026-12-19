# Messages (namespace `messages`)

Reads the person's message conversations on this Mac. It can't send or change
anything. You only see the conversations the person picked when they turned
Messages on for you; other conversations never appear.

Call it from a codemode program. `tools.messages.<operation>` sends
`ability_use` with ability `@cortexkit/ability-messages` and the action in
brackets, and returns the result object directly.

## Operations

### `tools.messages.conversations_list` (action `conversations.list`)
Input: `cursor` (string, optional), `limit` (integer 1-200, default 100).
Output: `items`, and `next_cursor` when there are more.
Each item: `id`, `title` (string or null), `participants` (list of strings),
`last_message_ms` (Unix time in milliseconds, or null), `truncated`.

### `tools.messages.messages_list` (action `messages.list`)
Input: `conversation` (required, a conversation id from
`conversations.list`), `since_ms` (optional, Unix time in milliseconds; only
messages sent at or after it), `cursor`, `limit` (1-200, default 100).
Output: `items`, and `next_cursor` when there are more.
Each item: `id`, `conversation`, `sent_ms`, `from_me` (true when the person
sent it), `sender`, `text`, `text_state` (`ok`, `absent` or `undecodable`;
it says why `text` is null: `absent` means the message carries no text, such
as a link preview or an iMessage app message), `truncated`. `sent_ms`,
`from_me`, `sender` and `text` can be null.

`truncated` lists the members that were shortened to fit size limits
(`title` and `participants` for conversations, `sender` and `text` for
messages).

## Paging

A list returns at most `limit` items. If the reply has `next_cursor`, call the
same operation again with the same input plus `cursor: next_cursor`. Stop when
`next_cursor` is absent.

## Example

```js
const chats = await tools.messages.conversations_list({});
const latest = chats.items
  .sort((a, b) => (b.last_message_ms ?? 0) - (a.last_message_ms ?? 0))[0];
if (!latest) return "No picked conversations";
const r = await tools.messages.messages_list({
  conversation: latest.id, since_ms: Date.now() - 3 * 86400000,
});
return r.items.map(m => ({ me: m.from_me, who: m.sender, text: m.text }));
```

Return only what you need: the program's return value is all you see.

## Errors

A failed call throws; `e.code` says why.

- `ability_grant_required` or `ability_off`: Messages is not on for you. Ask
  the person to turn it on in your settings in Alfonso.
- `ability_out_of_reach`: the person picked no conversations, or
  `conversation` is one they didn't pick. Use ids from `conversations.list`.
- `ability_scope_stale`: a picked conversation is gone. Ask the person to
  update their picks.
- `ability_input_invalid` or `ability_args_invalid`: fix the input.
- `ability_source_failed`, `ability_source_timeout`: Messages could not
  answer. Try again later.
