# Agent-data checkpoint replay fixtures

Each case pairs `<stem>.json` (the exact checkpoint bytes) with
`<stem>.expect.json` (the reader's expected behavior). The test copies each
case into a fresh isolated data home. The local marks store is empty and
in memory, no session door is configured, and no move is waiting. The privacy
route binds one verified synthetic session, `probe`, to Fonso `agent-x`.
Participant requests use the reserved Entorhinal caller.

An expectation has two nonempty arrays:

- `requests`, in wire order. Each entry has `method`, `params`, and exactly
  one of `result` (the full result JSON) or `error` (the error code string).
- `queries`, each with `fonso` (`agent-x`), `session` (`probe`), and `answer`
  (the full privacy answer JSON). Queries run before the first participant
  request (to check startup publication) and again after the last request.

The default floor file is `{"version":1,"floors":{"agent-data-cuts":3}}`.
Optional `floor` is a string whose UTF-8 bytes replace that file verbatim;
it can describe a malformed floor. Optional `checkpoint_absent: true` leaves
`cuts.json` absent on disk. A matching source `<stem>.json` is required even
then: the missing checkpoint must reach the participant's load, not fail
pair discovery. The test checks that no request rewrites the checkpoint
or the floor.

`reader/` holds hand-authored cases exercised by the default suite. The
missing-image case uses a successful checkpoint as its placeholder and
expects `agent_data.describe` to fail when that image is withheld.

`v3/` is reserved for writer-generated checkpoint goldens and their paired
reader expectations. Use exactly the stems in `required-v3.json`. The five
`replay-` stems hold the corresponding images after later replays. The
`diverged` case must distinguish the activated labels from its empty `last`
baseline: the reader answers `advanced`. Copy the pairs to this directory
in the reader checkout and run:

```sh
cargo test --locked -p cerebellum --lib agent_data::tests::fixture_replay::replay_v3_fixtures -- --ignored --exact
```

The ignored test fails without the directory, with missing or extra pairs,
or on any disagreement with the expectations.

In the writer checkout, the generator makes the checkpoints through the
participant's wire routes and writes the reader expectations alongside them.
Run the ignored generator in a writable checkout, or return the generated
files from the build server. The default reproduction test checks both files
of every pair byte for byte without rewriting them.

```sh
cargo test --locked -p cerebellum --lib agent_data::tests::writer_goldens::write_v3_goldens -- --ignored --exact
cargo test --locked -p cerebellum --lib agent_data::tests::writer_goldens::reproduces_v3_goldens -- --exact
```

Run the `advanced` assertion on the reader revision. The writer deliberately
answers `at_cut` for readable merged data regardless of additional labels.
For the reader control, use an isolated copy of the `diverged` pair with only
its `activated` map emptied: the same export baseline gives `at_cut` and the
privacy query is clear. Do not edit the committed `last` baseline.
