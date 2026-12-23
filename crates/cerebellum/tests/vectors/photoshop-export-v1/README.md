# Photoshop export handler recordings

These are Cerebellum's replies and its turn-on card, captured from the real
handlers against isolated test stores, a pretend Photoshop and a scripted
Approvals service. They are not recordings of Adobe Photoshop: no Apple Event is
sent, and no program is started or looked for. The documents, their numbers and
the home folder are made up.

The wording of the refusals and of the card is provisional until the product
owner has approved it.

| File | Payload |
| --- | --- |
| `list.json` | The Photoshop export row of an `ability_access.list` reply, before and after the ability is turned on for the agent. The reply's other abilities are left out, because they depend on the build. |
| `turn-on-card.json` | The request filed with Approvals when an agent uses the ability for the first time. |
| `documents.json` | A `documents` call and its reply. `front` marks the current document. `more` says whether more than 50 documents are open. |
| `export.json` | Two `export` calls: a PNG named after its document, and a JPEG with a quality and a name of its own. |
| `uncertain.json` | The reply when the export is lost after it has committed. The picture may exist, so the caller has to look before exporting again. |
| `refusals.json` | Each refusal of `documents` and `export`. `photoshop_failed` and `export_invalid` appear with and without an error number, which is Photoshop's or macOS's. The `expired` export with a longer message is one after which Photoshop shows another document than before. `cancelled`, `withdrawn` and `internal_error` are codes that other abilities answer with too, and have no message. `ability_input_invalid` appears once, for a refused `name`. |

An agent can also read answers that don't come from this ability, so they have
no sample here. A call that is stopped or runs out of its own time after the
export has committed answers `dispatch_outcome_unknown`, and the picture may
exist then too.

Every call has the call key `sample-call`. Only the home folder in `file` is
replaced, with `/Users/person`. Everything else comes from the handlers.

The same test checks that the journal, the saved call records, every refusal and
the process's log hold none of the names, numbers and paths of these calls.
Successful answers do hold them. They are kept in memory for a repeated call
key and never saved.

To regenerate, point `CEREBELLUM_PHOTOSHOP_RECORDING_OUTPUT` at an existing
writable folder (absolute path), then run on macOS or Linux with
`CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION=photoshop-export-ci`:

```sh
cargo test --locked -p cerebellum --features test-support --test photoshop_privacy
```

Copy the JSON files here and regenerate the sums with
`shasum -a 256 README.md *.json > SHA256SUMS`
in this directory. Without `CEREBELLUM_PHOTOSHOP_RECORDING_OUTPUT` the test
compares the handlers' replies with the checked-in bytes. They are the same
whether or not the build also offers the Apple Mail commands, which it does with
`CEREBELLUM_APP_COMMANDS_REVIEW_REVISION`.
