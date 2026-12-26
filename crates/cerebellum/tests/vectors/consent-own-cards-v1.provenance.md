# A module's own cards: where the samples come from

`consent-own-cards-v1/` is a byte-for-byte copy of Approvals'
`test-vectors/consent-own-cards-v1/` at commit
`b35b21460e86609cb4a00454faca37ce4f204f13`, for version 0.87.0. Its `README.md` and
`SHA256SUMS` are Approvals' own. SHA-256 of `SHA256SUMS`:
`c146bfa38ae919c2e632c17872a8b562c65f40b3e3fd4e65ae3222a5a2e22fd1`.

`card-settled-v1.1/` holds the three files of the sample
`cerebellum.cerebellum` and the `README.md` from `test-vectors/card-settled-v1.1/` at the
same commit, unchanged. The samples for other readers are left out, so its `SHA256SUMS` was
written here and covers only these files.

`cingulate_client/own_cards_vectors.rs` checks both. Replace a whole folder to take a newer
copy, and change the commit and the pinned checksums with it.
