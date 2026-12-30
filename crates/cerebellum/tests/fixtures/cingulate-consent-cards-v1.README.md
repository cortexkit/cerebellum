# cingulate-consent-cards-v1

The exact `consent.request` params cerebellum sends Cingulate for each of its
card kinds, one file per kind, built by the production card builders and
mapped by `crates/cerebellum-permissions/src/cingulate_client/card.rs`. `SHA256SUMS`
pins each file.

`every_legacy_card_kind_matches_its_golden` (in
`crates/cerebellum/src/cingulate_client/tests.rs`) renders every card anew and
compares it with its file and the sums. Beside it, `no_card_carries_a_next_step`
proves that the agent's next step stays off the card. The tests in
`crates/cerebellum/src/card_recordings/every_card_kind.rs` check each kind's request, urgency and
scope in a test of its own, so the test that fails names the kind that changed.

After a deliberate change to a card, run the golden test with
`CEREBELLUM_WRITE_CINGULATE_CARD_GOLDENS=1` to rewrite the files and the sums,
and review the diff: every byte here is what the operator's phone renders.
