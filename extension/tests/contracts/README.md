# Recorded contracts

Chrome updates the extension and the person updates cerebellum ("the service"),
so either can be the newer one. `../../PROTOCOL.md` ("Versions that differ") has
the rules. The recordings here hold both sides to them. Each folder is named
after a contract and holds what a service and an extension of that contract said
to each other while every action was used once:

- `../contracts.test.mjs` plays the recorded plans to **today's extension** and
  expects the recorded replies. It turns red when a change to the extension
  breaks a service that is already installed.
- `crates/cerebellum/src/user_browser/tests/recorded_contracts.rs` uses
  **today's service**, gives it the recorded replies and expects it to send the
  recorded plans. It turns red when a change to the service breaks an extension
  that Chrome hasn't updated yet.

`40/exchanges.json` was made from the sources of the first public version, by the
service's own code and the extension's own files. Only Chrome is a stand-in, one
small page in `page.mjs`, without embedded frames. Line 2 and the following hold
one exchange each: the tool action (`call`), the `plan` and all messages the
extension sent for it. Service tests use a shorter settle time than the real
service, so `navigation_settled` is false.

`40/exchanges-webp.json` was made with the extension of the same contract after
the service began to ask for screenshots as WebP. That plan and its reply differ,
and before it chooses an option in a list the service asks for the extension's
status once more, because newer extensions take the list along. Today's service
is held to this file. Today's extension is held to both,
because services of the first public version still ask for PNG.

## When a replay turns red

Change the code, not the recording. The old side is installed and won't change.
Put the new behaviour behind the question whether the other side has the new
contract: `ServiceContract.has` in the extension, `require_revision` in the
service.

One case is different: the service may send an old extension *different* plans on
purpose, as long as that extension understands them. Keep the old file then,
because installed services still send the old plans. Record the new plans beside
it, with the extension of that contract, and point `RECORDINGS` in
`recorded_contracts.rs` to the new file. The extension's test replays every file
in the folder.

## Adding a contract

Record a contract when its plans or replies differ from the last recorded one,
from the commit that is released:

1. Add a call to `use_the_browser` in `recorded_contracts.rs` if the contract has
   a new action or a new kind of plan. If the page can't answer a new Chrome
   command, teach it to in `page.mjs`. Keep what older recordings rely on: their
   replays must stay green.
2. From the repository's root, run
   `extension/tests/contracts/record.sh <file>`. It needs Cargo and Node, and
   uses no browser. The file is `extension/tests/contracts/<contract>/exchanges.json`.
3. Add the contract to `SUPPORTED` in `../contracts.test.mjs`, and its file to
   `RECORDINGS` in `recorded_contracts.rs`.

A call added in step 1 is also made against the older recordings, which don't
have it. Let `use_the_browser` make it only for the contracts that do.

## Removing a contract

Only on purpose, never to make a test green. Removing one means that people with
a service of that contract lose the extension at its next update, because Chrome
won't wait for them. Decide that with the person who releases, then remove the
folder, both list entries and the code behind `ServiceContract.has`.

Contract 40 is special: its services don't name their contract. If it goes, the
extension must refuse a service that stays silent. Never raise
`FIRST_PUBLIC_CONTRACT` instead: the extension would then tell those services
that it does what a later contract asks, which they can't know.
