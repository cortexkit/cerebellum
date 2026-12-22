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
| `withdrawals-unconfirmed.json` | The `save_unconfirmed` reply to `permissions.revoke`, `email_rules.add` and `ability_access.revoke` when the change is saved but an Apple Mail call it withdraws hasn't returned. `permissions.revoke` says "The rule is removed. …", because another rule may still allow the same email. `ability_access.revoke` says "Access is off. …". `email_rules.add` says "The rule is saved. …", because adding a Don't-allow or narrowing an Allow can leave some access on. The test registers a stand-in for the Apple Mail call and never contacts Mail. The rule id in the `permissions.revoke` request is replaced with a fixed one. Repeating either revoke answers the same while the call is outstanding; afterwards `permissions.revoke` answers `not_found` and `ability_access.revoke` answers `none`. Repeating `email_rules.add` would save a second rule. A revoke that arrives as a bus event from Approvals is not confirmed or acknowledged before the call has ended; its confirmation then says `revoked`. |
| `rule-removal-list.json` | `permissions.list` twice after `permissions.revoke` answered `save_unconfirmed`: while the Apple Mail call is outstanding, and after it returned. The removed rule allows nothing from the moment it is removed, but its row stays in the list, byte for byte as before, until the call has ended. The same goes for a rule that a bus event from Approvals removes, and for one that a narrower rule replaces. Cerebellum keeps the row only in memory. A rule saved again with the same content is a new rule with its own row. |
| `withdrawal-list.json` | `ability_access.list` twice after `ability_access.revoke` answered `save_unconfirmed`: while the Apple Mail call is outstanding, and after it returned. While it is outstanding, the Mail Drafts row has `state: "none"`, `withdrawal: "unconfirmed"` and the `message` that `ability_access.revoke` answered. The second reply has neither `withdrawal` nor `message`: they appear and disappear together. No other row ever has them. `ability_access.get` for Mail Drafts carries the same two members beside `state`. Cerebellum keeps the mark only in memory. |
| `withdrawal-timed-out.json` | `permissions.revoke` and then `ability_access.revoke`, each when the Apple Mail call it waited for ended by timing out, and each followed by the same request repeated. Mail may still act on a call that timed out, so the first reply is `save_unconfirmed`. The repeat has no call left to wait for and answers `not_found` or `none`. `email_rules.add` treats a timeout the same way. A call that ends with any other error counts as returned. |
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
cargo test --locked -p cerebellum --lib a_removed_rule_stays_listed_until_the_sends_it_allowed_have_returned
cargo test --locked -p cerebellum --lib the_ability_list_marks_an_unconfirmed_mail_withdrawal_until_the_call_returns
cargo test --locked -p cerebellum --lib a_change_that_waited_on_a_timed_out_mail_call_is_unconfirmed_once
```

Copy the JSON files here and regenerate the sums with
`shasum -a 256 README.md *.json > SHA256SUMS`
in this directory. Without `CEREBELLUM_MAIL_RECORDING_OUTPUT` the tests compare
the handler recordings with the checked-in bytes.
