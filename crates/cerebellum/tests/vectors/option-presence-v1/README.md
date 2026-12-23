# A choice that asks for "Verify it's you" by itself (0.70.0)

An email card with three choices, recorded from the real consent handler. "Send"
stays one press. "Always allow emails to zoe@example.com" saves a lasting
permission, so this option alone carries `require_presence: true`. The
[filing](../../docs/contracts/consent-requester-v2.md#a-choice-with-its-own-check-0700)
and [reading](../../docs/contracts/consent-phone-v2.md#a-choice-with-its-own-check-0700)
rules are in the contracts.

- `phone.json`, `paired-desktop.json` and `local-desktop.json` each record one
  card on that route: list and get with and without the `option-presence`
  feature, the opened preview, an answer from an app that wasn't offered the
  choice, an answer without a passed check, the accepted answer, the settled
  card, and what the requester reads back. `operator_confirms` holds the
  questions Approvals sent to the daemon. It is empty for the phone, which runs
  its own check and sends `userPresence: "verified"`. On both Desktops the first
  question is declined and the second is confirmed.
- `send-without-check.json` records "Send" on the same card. No route asks for a
  check, and the requester reads no `presence`.
- `filing-refusals.json` records `require_presence` that isn't `true`, on a
  decline, and on another card kind.

All names, addresses and ids are invented. To regenerate the files and
`SHA256SUMS`, run:

```sh
cargo run -p cingulate-vectors --example generate_option_presence_vectors --locked
```

Append `-- --check` to compare without writing.
