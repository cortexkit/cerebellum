# Writing in Apple Mail

`mail_drafts.create_draft` saves an unsent draft in Apple Mail.
`mail_drafts.send` asks Apple Mail to send a message; `rule_pending: true` in the reply means that the person's lasting permission for this address was signed but doesn't count yet. When calling `ability_use` directly, put a unique `call_key` on the request envelope for each new `send`. Reusing that key for the same call cannot send again while its call record is retained.

Both operations take `to` (1–50 bare email addresses), `subject`, and `body`, with an optional bare `from` address. They do not read mailboxes or support Cc, Bcc, HTML, or attachments.
