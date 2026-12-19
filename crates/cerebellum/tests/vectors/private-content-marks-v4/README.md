# Private-content marks reader rollback vectors

`v4-populated.json` contains exact head and run rows with vetoes, legacy marks,
and an imported agent flag. `v4-empty.json` still requires a v4 reader even
though it has no rows. `format-floor.json` is their separate floor sidecar,
never a marks input. The three legacy controls are raw marks files; their
tests generate an independent matching floor for each case. All six JSON
files are pinned in `SHA256SUMS`. The data and timestamps are synthetic.

On the revision that reads v4 but still writes legacy stores in their prior
format, check the pins and deliver unrelated marks through the reply path.
Both v4 files stay v4, and the legacy inputs project the new mark without
raising the version to v4:

```sh
cargo test --locked -p cerebellum --lib private_content_marks_tests::rollback_vectors::
```

For the historical exercise, copy this vector directory to the same relative
path in a separate worktree at `758f75145`. From that worktree's root, apply the
one-line registration patch and run the historical filter:

```sh
git apply crates/cerebellum/tests/vectors/private-content-marks-v4/register-historical-reader.patch
cargo test --locked -p cerebellum --lib private_content_marks_tests::rollback_historical::
```

The harness source, `historical_reader.rs.in`, is deliberately unregistered in
the reader tree. On the old reader, both v4 files must fail closed without
changing either the marks bytes or the floor after a write attempt. The v1
control upgrades to v2 on write; v2 and v3 keep their formats and the old
category replies. The harness uses a fixed clock and a separate scratch
directory, marker and floor for each case. It does not open the operator's data.
