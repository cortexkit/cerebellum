# private_content.query v2 vectors

These Broca requests name the exact `{owner,ref,scope_epoch}` tuple. The
production-wire test supplies a live supervisor stamp for a marked head and
for an unmarked flow. When a different owner claims the same ref and epoch as
the marked head and the supervisor answers `not_live`, the reply lists all
three sources rather than disclosing the head's actual source list.

The v2 request bytes were generated from the tuple shape and the existing
frame layout. The marked, unmarked and unknown-field replies are unchanged
from v1; the unknown-owner reply pins the conservative v2 answer. The test
compares these pins against the actual handler frames: `body_utf8` is the exact
JSON body and `wire_hex` is the frame header followed by its body. The browser
mark comes from a synthetic snapshot; no page content or login evidence is
included in the vectors.

`SHA256SUMS` pins this README and all JSON files. To compare:

```sh
cargo test --locked -p cerebellum --test it private_content_query_v2::private_content_query_wire_shapes_match_their_goldens
```

For a deliberate contract change, set
`CEREBELLUM_WRITE_PRIVATE_CONTENT_QUERY_VECTORS=1` in a writable checkout and
run that test to recapture the frames and checksums.
