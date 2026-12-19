# Mail (namespace `mail`)

Reads the person's mailboxes and mail. It can't send, move or change
anything. You only see what the person picked when they turned Mail on for
you; mail elsewhere never appears. On a Mac they pick accounts: you see every
mailbox of those accounts, including ones added later, except Junk, Spam and
Trash. On Windows they pick Outlook folders.

Call it from a codemode program. `tools.mail.<operation>` sends `ability_use`
with ability `@cortexkit/ability-mail` and the action in brackets, and returns
the result object directly.

## Operations

### `tools.mail.mailboxes_list` (action `mailboxes.list`)
Input: `cursor` (string, optional), `limit` (integer 1-200, default 100).
Output: `items`, and `next_cursor` when there are more.
Each item: `id`, `title`, `account` (each string or null), `truncated`.

### `tools.mail.messages_list` (action `messages.list`)
Input: `mailbox` (required, a mailbox id from `mailboxes.list`), `since_ms`
(optional, Unix time in milliseconds; only mail dated at or after it),
`cursor`, `limit` (1-200, default 100).
Output: `items`, and `next_cursor` when there are more.
Each item: `id`, `mailbox`, `date_ms`, `from` (`{name, address}` or null),
`to` and `cc` (lists of `{name, address}`; `name` can be null), `subject`,
`read`, `flagged`, `truncated`. `date_ms`, `subject`, `read` and `flagged`
can be null. A summary has no body.

### `tools.mail.messages_get` (action `messages.get`)
Input: `id` (required, a message id from `messages.list`).
Output: `item`, with the `messages.list` members plus `body` (plain text or
null) and `body_state` (`ok`, `no_plain_text`, `not_downloaded` or
`undecodable`; it says why `body` is null).

`truncated` lists the members that were shortened to fit size limits
(`from`, `to`, `cc`, `subject`, and `body` for `messages.get`).

## Paging

A list returns at most `limit` items. If the reply has `next_cursor`, call the
same operation again with the same input plus `cursor: next_cursor`. Stop when
`next_cursor` is absent.

## Example

```js
const boxes = await tools.mail.mailboxes_list({});
const inbox = boxes.items.find(b => b.title === "Inbox");
if (!inbox) return "No picked inbox";
const r = await tools.mail.messages_list({
  mailbox: inbox.id, since_ms: Date.now() - 86400000,
});
return r.items.filter(m => !m.read).map(m => ({ from: m.from?.address, subject: m.subject }));
```

Return only what you need: the program's return value is all you see.

## Errors

A failed call throws; `e.code` says why.

- `ability_grant_required` or `ability_off`: Mail is not on for you. Ask the
  person to turn it on in your settings in Alfonso.
- `ability_out_of_reach`: the person picked nothing, or `mailbox` is outside
  their picks (or is Junk, Spam or Trash). Use ids from `mailboxes.list`.
- `ability_item_not_found`: the message doesn't exist or is outside the
  person's picks.
- `ability_scope_stale`: a picked account or mailbox was removed. Ask the
  person to update their picks.
- `ability_input_invalid` or `ability_args_invalid`: fix the input.
- `ability_source_failed`, `ability_source_timeout`: the mail app could not
  answer. Try again later.
