# Apple Mail source replies

Each JSON file is an ordered array of samples recorded from the service using
scripted Apple Mail and isolated test stores. `case` describes the example and
`caller` names the authenticated route; neither is sent in the request.
`request` and `reply` are the JSON frame bodies. Addresses, account names and
times are invented. The random parts of positions, batch references and gap
IDs are replaced after recording, keeping the same ID wherever it recurs.

- `addresses.json`: two accounts, duplicate addresses before and after a rename,
  an unreadable account, automation permission not requested, Mail closed and
  no accounts. A failed inventory isn't an empty list.
- `state.json`: a completed check, a gap, Mail closed with the gap still present,
  and a stale assignment revision.
- `batches.json`: a frozen batch and retries, changed evidence, accepting and
  discarding, settlement across an edit, a lost reply and lost history, and
  refusals and temporary states. `mail.next_batch` also carries the settlement
  request; there is no separate settlement operation.
- `refusals.json`: calls outside each route's Mail operations. A general route
  error body has top-level `code` and `message`; a Mail operation refusal has
  an `error` envelope.
- `access.json`: the Mail reader row of `ability_access.list` with
  `apple_mail_access` of `none`, `granted` or `unknown`. This file doesn't say
  whether a Fonso is limited; the assignment registry supplies that fact.

## Recording

Point `CEREBELLUM_MAIL_SOURCE_RECORDING_OUTPUT` at an existing absolute
directory and run:

```sh
CEREBELLUM_MAIL_SOURCE_REVIEW_REVISION=mail-source-ci \
  cargo test --locked -p cerebellum --lib mail_source_vectors
```

Copy the JSON files here and run `shasum -a 256 README.md *.json > SHA256SUMS`
in this directory. Without the output variable the tests compare the arrays
and verify the checksums. No real Mail account or desktop session is needed.
