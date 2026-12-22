# Bridge peer checks

On Linux and Windows, Browser and Computer Use and its Chrome native host prove to
each other that they are the released programs. Each one checks the program file of
the other on every connection:

1. The peer runs from the install folder: beside the checking program, under its
   fixed name, and that folder can't be changed by another account
   (`install_place`). This stops a signed copy that runs from another folder. It
   doesn't stop a library that somebody puts into the install folder itself.
2. The file ends in a `CKPEER02` trailer that names its signing key
   (`peer_trailer_v2`). The key must be active or retired in the newest CortexKit
   key list on this computer, and the signature, role, target and image digest must
   match (`peer_trust`).

The list is signed by CortexKit's root key and kept in the `trust` folder of the
CortexKit data folder. Neither program fetches a list. When a list is shipped with
the program, it can start an empty store but can never replace a newer list.
While a peer is connected, each side reads the list again about once a minute.
It closes the connection when the key was withdrawn or the list became unusable.

`production_root` returns the root key. It doesn't exist yet, so every peer is
refused with `local_state_unusable`, and releases can't be signed.

Verification blocks. The caller owns the deadline and the checks that the process
is alive. The signed version isn't compared with the caller's.

## Signing tool

Build it with
`cargo build --locked --release -p cerebellum-bridge-protocol --bin peer-trailer`.

| Command | What it does |
| --- | --- |
| `trust-root` | Prints which root key the tool trusts: `production`, or `throwaway` in a test build. |
| `newest-key-list OUT FILE...` | Checks downloaded lists and writes the newest verified one to `OUT`. |
| `check-key --key-list FILE KEY_ID` | Checks that the key is active in the list. |
| `check-private-key --key-list FILE KEY_ID` | Also checks that the private key on stdin belongs to that ID. |
| `sign --key-list FILE KEY_ID PATH ROLE TRIPLE VERSION` | Does both checks, then adds the trailer in place. |
| `verify --key-list FILE PATH ROLE TRIPLE` | Checks a signed file as an installed peer would. |
| `assert-unsigned PATH` | Refuses a file that ends in the magic of a trailer, even a damaged one. |

The private key is an Ed25519 key in PKCS#8 PEM form. `FILE` must be signed by the
root key. The tool remembers it in the key list store of the computer it runs on and
refuses an older one from then on. Roles are `cerebellum` and `host`.

Sign after every other step that changes the file. Only Windows Authenticode signing
may follow. The tool refuses a Windows program whose sections reach past the end of
the file, because Windows could load the trailer as a part of the program.

## Releasing

Before signing or promoting a release, `scripts/release/fetch-key-list.sh` fetches
`/.well-known/cortexkit-keys.json` from `cortexkit.io`, `models.cortexkit.io` and
`rdv.cortexkit.io`. The signing tool skips downloads it can't verify against the
production root. It stops the release if none verify, if two verified files at the
same list number differ, or if the newest download cannot replace the list in the
source. The same list or a valid newer list is fine; an older one is not. Before
signing, the tool checks that the signing key is active and that the private key
matches the listed public key.

When the first production list is available, check it into
`resources/cortexkit-keys.json` beside this README and include it in `BUNDLED_LISTS`
in `src/peer_trust.rs`. Until then the program has no built-in list.

The scripts call the tool through `scripts/release/peer-signing.sh`. A release needs
a tool that trusts the production root. A rehearsal makes its own root, list and key
without contacting the public addresses. It needs a tool built with
`--features bridge-test-identities`. The programs in a rehearsal are ordinary
release builds, so they refuse each other.

## Test builds

`bridge-test-identities` replaces the production root by a test root whose private
key is in this repository. Such a build reads its key list only from the folder
named by `CK_BRIDGE_TEST_DATA_DIR`, and expects the programs under the names
`ckdev-cerebellum` and `ckdev-cerebellum-native-host`. The feature doesn't compile
in a release build (`trust_root/release_guard.rs`).

`tests/fixtures/peer-trailer-v2.json` holds files from an independent implementation
of the format.
