# Permission request v1 wire samples

Each pair is the exact JSON request and reply body, without a trailing newline.
`SHA256SUMS` pins the bytes. All callers and readings used by the tests are
synthetic.

`screen`, `calendar`, `reminders` and `contacts` show a request without a grant
seen yet. `screen-granted` and `screen-restart` distinguish a grant seen by the
running module from one seen only by a fresh copy. The other rows show a declined
permission, a missing reader, and an indeterminate reading. `invalid` and
`unstamped` are refusals.
