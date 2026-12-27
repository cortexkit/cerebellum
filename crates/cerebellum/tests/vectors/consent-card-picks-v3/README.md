# A pick list in two layers

A person decides which mail a Fonso may read: whole accounts first, or single mailboxes in
them. Names, addresses and ids are invented. All cards lie in one scratch store, and every
reply is the exact bytes of the real handler. The rules are in the
[requester](../../docs/contracts/consent-requester-v2.md#two-layers-in-a-pick-list-0890) and
[phone](../../docs/contracts/consent-phone-v2.md) contracts; the capability is
`card-pick-layers/v1`.

| Card | What the app sends | What it shows |
|---|---|---|
| `account-and-junk` | `["s1","s4"]` | A whole account, and its Junk, which stays out until it's ticked itself. |
| `two-mailboxes` | `["s3","s7"]` | Single mailboxes of two accounts. The second account has 120 `more` that aren't in the list. |
| `flat-list` | `["s1","s2"]` | An app that doesn't draw the layers lets a person tick a mailbox beside its account. Approvals takes that, and the requester passes over `s2`. `max` leaves room for it. |

For each card: `-filing` (the requester), `-phone-get` and `-desktop-get` (the same list with
`staysOut`), `-phone-answer`, and `-requester-get` with the `selections` as they were sent.
`phone-history` keeps the labels of what was ticked.

`refused-*` are filings that Approvals doesn't take: an option in one that doesn't exist
(`in-nobody`), in one that lies in another itself (`in-a-mailbox`), or not directly after its
own (`not-directly-after`); `stays_out` with `false` or without `in`; and `more` beside `in`. Their replies are the
`code` and `message` of the error.

```sh
cargo run -p cingulate-vectors --example generate_card_pick_layers_vectors --locked
cargo run -p cingulate-vectors --example generate_card_pick_layers_vectors --locked -- --check
```
