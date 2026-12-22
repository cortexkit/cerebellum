# Apple Mail handler recordings

These are Cerebellum's provider and requester payloads, captured from the real
handlers against isolated test stores, stand-in Mail accounts, and a scripted
Approvals service. They are not recordings of Apple Mail or of a phone session.
The upstream Approvals vectors (including its original stand-ins) are preserved
byte for byte alongside this directory.

A Don't-allow blocks a send before any mutating Apple Event. The account-list
read comes first, so even a blocked call may issue that read before the refusal.

| File | Payload |
| --- | --- |
| `management.json` | Sender inventory, adding reviewed rules, save and operator-confirmation refusals, and the actual `permissions.list` provider reply with two Apple Mail `email_scope` rows. Cerebellum always includes `email_scope`; Approvals forwards it only to clients declaring `email-scope`. |
| `withdrawals-unconfirmed.json` | The `save_unconfirmed` reply to `permissions.revoke`, `email_rules.add` and `ability_access.revoke` when the change is saved but an Apple Mail call it withdraws hasn't returned. `permissions.revoke` and `ability_access.revoke` say "Access is off. …". `email_rules.add` says "The rule is saved. …", because adding a Don't-allow or narrowing an Allow can leave some access on. The test registers a stand-in for the Apple Mail call and never contacts Mail. The rule id in the `permissions.revoke` request is replaced with a fixed one. Repeating either revoke can confirm the withdrawal once the call returns. Repeating `email_rules.add` would save a second rule. |
| `tool-envelope-refusal.json` | Original tool request body with an escaped duplicate key, and the error frame's body. The dispatcher refuses the duplicate key before replaying the cached result. |
| `send-card.json` | The request filed with Approvals for a `send` with no matching Allow rule, including the complete transient email preview. |

Only volatile values are normalized: rule ids and wall-clock timestamps (shared
between Add and List), the review id and the remaining time on the card. The
provider sorts its rows by random rule id; the recording orders those rows by
stand-in account before assigning reproducible ids. The email text, error bodies,
labels and remaining fields come from the handlers.

To regenerate, point `CEREBELLUM_MAIL_RECORDING_OUTPUT` at a new writable output
directory (absolute path), then run with
`CEREBELLUM_APP_COMMANDS_REVIEW_REVISION=mail-recordings-test`:

```sh
cargo test --locked -p cerebellum --features test-support --test mail_privacy
cargo test --locked -p cerebellum --lib apple_mail_management_recordings_use_real_provider_rows
cargo test --locked -p cerebellum --lib settings_withdrawals_are_unconfirmed_while_a_mail_call_is_outstanding
```

Copy the JSON files here and regenerate the sums with
`shasum -a 256 README.md management.json send-card.json tool-envelope-refusal.json withdrawals-unconfirmed.json > SHA256SUMS`
in this directory. Without `CEREBELLUM_MAIL_RECORDING_OUTPUT` the tests compare
the handler recordings with the checked-in bytes.
