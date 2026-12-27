# Reported removals in the history

Each sample shows the module's route, its calls and replies, and the next
`consent.history` reply. Names, device fingerprints and ids are invented.
The handler uses a fixed clock and a fresh scratch store for each case.

- `plugin-off`: one Fonso loses access on all computers.
- `duplicate-permission`: two ids gave the same access; the history shows it once.
- `server-removed`: three Fonsos lose 70 permissions in one press; 64 are listed.
- `ability-reduced`: two calendar picks are removed on a paired device.
- `denial-removed`: the permission was a “Don't allow”.
- `without-by`: the module didn't know which device was used.
- `repeat`: the same report comes twice, and then the same id comes with other
  text. The first entry stands.
- `refusals`: invalid parameters, calls from other routes, and a store write
  failure leave no entry.

Run `cargo run --locked -p cingulate-vectors --example generate_history_removals_vectors`
to rebuild the samples. Pass `-- --output DIRECTORY` to write elsewhere, or
`-- --check` to compare them without writing.
