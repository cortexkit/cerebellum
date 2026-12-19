# image.resolve v2 vectors

These Broca requests name the exact `{owner,ref,scope_epoch}` tuple rather
than a bare ref. The production-wire test supplies a live supervisor stamp
for the success case. An unrelated scope is denied without a supervisor lookup.

The v2 request bytes were generated from the tuple shape and the existing
frame layout. The reply frames, including `success.bin`, are unchanged from
v1. The test compares these pins against the actual handler frames: `body_utf8`
is the exact JSON body and `wire_hex` is the frame header followed by its body.
The random handle is replaced with the recorded handle of the same length
after the exchange. No real screenshot or operator data is used.

`SHA256SUMS` pins this README, all JSON files, and the binary body. To compare:

```sh
cargo test --locked -p cerebellum --test it image_resolve_v2::image_resolve_wire_shapes_match_their_goldens
```

For a deliberate contract change, set `CEREBELLUM_WRITE_IMAGE_RESOLVE_VECTORS=1`
in a writable checkout and run that test to recapture the frames and checksums.
