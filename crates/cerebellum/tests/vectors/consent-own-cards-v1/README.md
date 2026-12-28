# A module's own cards, without a session (0.87.0)

How a module reads and closes, on its own route, the cards that it filed for its
sessions. Approvals declares `consent-own-cards/v1` in `capabilities.provides`. The
rules are in
[A module's own cards](../../docs/contracts/consent-requester-v2.md#a-modules-own-cards-0870).

In the first three scenarios Browser and Computer Use files a card for a Fonso's session,
and the call ends before anybody answers. The last one is about `consent-take-over/v1`, see
[The same question from another session](../../docs/contracts/consent-requester-v2.md#the-same-question-from-another-session-0870).

| File | What it shows |
|---|---|
| `late-yes.json` | The person chooses "Always allow" minutes later. The module reads the answer without a session, saves it, reports that this one use didn't happen, and acknowledges it. |
| `by-id.json` | The module looks up the open card by its id and takes it back. |
| `limits.json` | Without `all_scopes` the module gets only cards filed on its own route. A session, a value other than `true`, another module and `consent.await` don't get further. |
| `take-over.json` | Service Connections files a card for a Fonso's program, and the program ends. The next program of the same Fonso asks the same and gets the open card. |

Each file is `{"case": "...", "steps": [...]}`, and every step is one call through the
real handler:

- `story`: what happens.
- `route`: who called. `session` is the module in the Fonso's session, `module` the same
  module on its own route, `other_module` Service Connections on its own route, `first_program`
  and `next_program` Service Connections called by two programs of one Fonso, `phone` a
  paired phone.
- `clockMs`: the computer's clock at the call.
- `request`: the request envelope `{"method": ..., "params": ...}`.
- `reply`: `{"result": ...}`, or `{"code": ..., "message": ...}` for a refusal.

All ids are invented. To regenerate the files and `SHA256SUMS`, run:

```sh
cargo run -p cingulate-vectors --example generate_consent_own_cards_vectors --locked
```

Append `-- --check` to compare without writing.
