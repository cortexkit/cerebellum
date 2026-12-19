# `tool.catalog` v2 examples

These are captures from Cerebellum's production frame handler on macOS, with
release keys unset. The test simulates a Fonso’s own session, not a worker or
an automation. The session data names Prefrontal as the service that authorized it.
The fixture configures a browser and admits only `computer.wait` for the computer
tool. No desktop or browser is opened. The samples show the catalog envelope,
including `browser_use` at `1.3.0` and `computer_use` at `1.0.0`. The selected
`ability_use` is at `1.0.0` but is not direct in these samples. The examples do
not prescribe release action lists.

| File | Reply |
| --- | --- |
| `empty-direct.json` | A catalog with no direct tools. |
| `browser-direct.json` | Only `browser_use` and its capability guide. |
| `browser-and-computer-direct.json` | `browser_use`, `computer_use` and their guides. |
| `digest-only.json` | Only `generation` and `catalog_digest` for the browser-only selection. |
| `preset-refused.json` | An `Error` frame with `invalid_request` for `preset`. |

`body_utf8` and `wire_hex` capture the exact frame body and the complete frame,
respectively. `SHA256SUMS` covers the five JSON files and this README.
`../tool-catalog-v1/` remains the immutable unversioned capture.

```sh
cargo test --locked -p cerebellum --test it tool_catalog::vectors::tool_catalog_vectors_match_production_and_checksums -- --exact
```

For an intentional capture, run the command once on macOS with
`CEREBELLUM_WRITE_TOOL_CATALOG_VECTORS=1`, then without that variable to check the
result byte for byte. The write run never updates v1. Other platforms check the
file inventory and checksums without comparing their catalogs to these samples.
