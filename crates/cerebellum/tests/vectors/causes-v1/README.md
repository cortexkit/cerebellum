# Replies that say what went wrong as facts

Real replies of Cerebellum to the settings (`ability_access.*`) and to Approvals
(`permissions.revoke`, `permissions.record`), from isolated stores and with made-up
names. Each file is one frame body without the frame header. The final newline isn't
sent. `SHA256SUMS` hashes the complete files, with that newline.

Beside everything that a reply had before, it now has a list `causes`: what happened as a
`code`, which kind of trouble that is as a `group`, and the values that a sentence needs.
An app makes the sentence from it in the person's language. A reader that doesn't know the
list ignores it and finds the same reply as before.

The codes are listed in `docs/module/causes-cerebellum.json`, which is also what
`ck-cerebellum --causes` prints. The form is that of the crate `cortexkit-causes`.

## Where the list stands

| Reply | Place |
| --- | --- |
| an answer with an `outcome` | `causes` beside `outcome` |
| `ability_access.get` and a row of `ability_access.list` with `withdrawal` | `causes` beside `withdrawal`, inside of `result` |
| an error frame (`code`, `message`) | `detail.causes`, also where there was no `detail` before |

The files named `ability_access.*.updating` and `permissions.*` are error frames, except
for `permissions.revoke.save_unconfirmed`.

## `started`

`"started": "no"` says that it's certain that nothing was changed. It stands on each
refusal of `ability_access.grant` that comes before the row is saved, and on a refusal of
`permissions.revoke` that comes before anything is removed. If saving failed, it's
missing, because the change can still be there. A reading and a state never have it.

## What has no causes

`operator_authority_required` and `invalid_request` have none, because only a faulty app
gets them. The one exception is `address_invalid`: the person typed that. What a Fonso
reads (`ability_use`, `browser_use`, `computer_use`) and the cards have none either.

## Checking and recording

`crates/cerebellum/tests/fixtures/replies-before-causes.json` has the same replies from
before the list was added. The tests check that the replies match except for the causes
and the revised revocation wording during a pause, that every cause stands in the published
list, and that the replies are the recorded ones. The first
build includes Apple Mail but not support for installed abilities. It checks the
reply when that support is missing. The second build checks what happens when the
publisher has revoked a version, the platform is unsupported, the copy is damaged,
or the system cannot enforce the requested access.
The review values below are only for tests:

    unset CEREBELLUM_ABILITY_PACKAGE_HOST_REVIEW_REVISION
    CEREBELLUM_APP_COMMANDS_REVIEW_REVISION=app-commands-ci \
    CEREBELLUM_MAIL_ADDRESS_REVIEW_REVISION=mail-address-ci \
      cargo test --locked -p cerebellum --lib -- ability_access permissions:: \
      fleet_permissions::tests fleet_permissions_wire_tests:: ability_catalog::
    CEREBELLUM_ABILITY_PACKAGE_HOST_REVIEW_REVISION=ability-package-host-ci \
      cargo test --locked -p cerebellum --lib -- \
      key_then_revocation_then_platform_refuse_without_loading_package_bytes \
      settings_say_that_the_copy_of_an_ability_is_damaged \
      linux_app_reach_is_listed_but_unenforceable_without_loading_the_copy

To record, also set `CEREBELLUM_RECORD_CAUSES` to the absolute path of a folder. The tests
then write the files there instead. Three of them need Linux: `reach_unenforceable`, and
the sentences of the shared permissions, which say more on a Mac. Copy the files here,
look at what changed, and write `SHA256SUMS` again in this folder:

    shasum -a 256 README.md *.json > SHA256SUMS
