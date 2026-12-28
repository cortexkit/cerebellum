# Mail (namespace `mail`)

Reads the person's mailboxes and mail. It can't send, move or change
anything. The person may allow individual mailboxes or whole Apple Mail
accounts, including mailboxes added later. Junk, Spam and Trash are usually
not readable unless the person explicitly picks those mailboxes.

Call it from a codemode program. `tools.mail.<operation>` sends `ability_use`
with ability `@cortexkit/ability-mail` and the action in brackets, and returns
the result object directly.

## Operations

### `tools.mail.mailboxes_list` (action `mailboxes.list`)
Input: `cursor` (string, optional), `limit` (integer 1-200, default 100).
Output: `items`, and `next_cursor` when there are more.
Each item: `id`, `title`, `account` (each string or null), `truncated`.
When you name a mailbox to the person, use its account name and title, never its id.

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
null) and `body_state`, which says where `body` came from or why it is null:
`ok` (the message's plain-text part), `html` (text converted from the
message's HTML part; formatting, images and links are dropped), `no_text`
(the message has no plain-text or HTML part), `not_downloaded` or
`undecodable`. Text converted from an HTML-only message can include text
the sender hid with styling.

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
- `ability_out_of_reach`: the person picked no mailboxes, or `mailbox` is one
  they didn't pick. Use ids from `mailboxes.list`.
- `ability_item_not_found`: the message doesn't exist or is outside the
  person's picks.
- `ability_scope_stale`: a picked mailbox or account is gone. Ask the person to
  update their picks.
- `ability_input_invalid` or `ability_args_invalid`: fix the input.
- `ability_source_failed`, `ability_source_timeout`: the mail app could not
  answer. Try again later.
