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

After the writer upgrade, the same filter checks that a new delivery adds
an exact row to each legacy input without projecting it into the legacy
members. The original marks remain legacy vetoes. The lower-version
serializer has a separate typed-input test under `private_content::format_tests`.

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

## Hand off files from the actual writer

The six pinned files above test the decoders independently of the writer.
To check the upgrade itself, generate four cases from a build that writes
exact session rows. Two start with a v3 store and two start with no file.
For each starting state, one save completes and the other fails at the
marks rename, after the floor has reached 4. The bundle preserves the
marks, floor and shutdown marker as bytes, or `null` for an absent file.

From the writer root, use a fresh output directory and two clean, disposable
worktrees. Set `OLD` to the root at `758f75145` and `READER` to the root at
`5fb052c1c`. Do not reuse the worktree from the historical exercise above.

```sh
set -eu
vectors="$PWD/crates/cerebellum/tests/vectors/private-content-marks-v4"
bundle="$(mktemp -d)/handoff.json"
CK_MARKS_WRITER_OUTPUT="$bundle" cargo test --locked -p cerebellum --lib -- \
  --ignored --exact private_content::format_tests::export_first_save_handoff
test -s "$bundle"
check_reader() (
  cd "$1"
  test "$(git rev-parse HEAD)" = "$(git rev-parse "$2^{commit}")"
  test -z "$(git status --porcelain)"
  support=crates/cerebellum/tests/support
  git apply "$vectors/register-handoff.patch"
  cp "$vectors/reader_handoff.rs.in" "$support/private_content_handoff.rs"
  cp "$bundle" "$support/private_content_handoff.json"
  CK_MARKS_READER_VERSION="$3" cargo test --locked -p cerebellum --lib -- \
    --exact private_content_marks_tests::handoff::actual_writer_handoff
)
check_reader "${OLD:?}" 758f75145 3
check_reader "${READER:?}" 5fb052c1c 4
```

Require one passing test in each run. Both readers must preserve the floor.
The v4 reader must preserve committed rows and recover interrupted saves as
v4. The historical store refuses committed v4 bytes but can still write v3
after an interruption. This direct store test is not a staging check: never
roll back to a reader whose supported version is below the recorded floor.
