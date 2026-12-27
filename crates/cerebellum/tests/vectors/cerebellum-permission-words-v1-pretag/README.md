# Browser and Computer Use permission row words

`rows.json` is a `permissions.list` result with invented app, website and email
permissions. The same code builds these rows and the live list. They cover the
wording for the two labels, joined website sentences, and the problem text of a
permission that is not yet in effect. Names such as the app and mail account
stay as written. The `words` member is for display, not part of a permission.

From the repository root, record the sample and refresh its checksums:

```sh
dir="$PWD/crates/cerebellum/tests/vectors/cerebellum-permission-words-v1-pretag"
CEREBELLUM_WRITE_PERMISSION_WORDS="$dir/rows.json" \
  cargo test --locked -p cerebellum --lib permission_word_samples_match_the_published_rows
(cd "$dir" && shasum -a 256 README.md rows.json > SHA256SUMS)
```

Without the environment variable, the test compares the recorded bytes and
checksums. The sample includes mouse permissions even when live inventory for
them is not enabled in the build.
