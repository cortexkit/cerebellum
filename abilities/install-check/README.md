# Install check

`@cortexkit/ability-install-check` is a test package for checking that installing
abilities works. Its only operation, `page.title`, takes `{}` and returns the
title observed by the ability's own browser at `https://example.com`. The site
must be picked when turning the ability on. There are no acting operations.

## Rebuild

Use Rust 1.100.0 with the `wasm32-unknown-unknown` target. From the repository root:

```sh
rustup target add --toolchain 1.100.0 wasm32-unknown-unknown
RUSTFLAGS='-C target-cpu=mvp -C target-feature=+bulk-memory -C link-arg=--compress-relocations' \
  cargo +1.100.0 build --locked --release --target wasm32-unknown-unknown \
  --manifest-path abilities/install-check/guest/Cargo.toml \
  --target-dir target/ability-install-check
cp target/ability-install-check/wasm32-unknown-unknown/release/ability_install_check.wasm \
  abilities/install-check/module.wasm
```

`ck.json` inventories the exact package files. If a member changes, update its
byte count and SHA-256 before previewing the release. The dependency-free guest
does not use the Rust standard library and is not a member of the Cerebellum
workspace.
