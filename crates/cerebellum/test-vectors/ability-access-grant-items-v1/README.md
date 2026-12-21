# Ability access grant items v1

These samples show `ability_access.grant` with `params.items`: up to 16
abilities turned on for one agent under a single operator confirmation. The
manifest advertises support through `ability-access-grant-items/v1`. Callers
on a paired device detect the items form from `grant_items` on the
`ability_access.list` result. Its `max` is the maximum batch size; older builds
omit `grant_items`. The single form (`ability`, `reach_digest`, `picks` at the
top of `params`) is unchanged.

The grant replies come from Cerebellum's real management handler on a Desktop
operator route, with the Linux built-in Calendar and Reminders abilities, a
test package Notes (`@example/ability-notes`) that reaches two apps, Editor
and Writer, and an in-memory choice source offering two calendars per store:
option 0 (`live`) and option 1 (`other`). The same `accepted` exchange is also
replayed on a paired production phone route and a paired app route, and must
produce identical bytes. No live store, journal or operator is needed.

| File | What it shows |
| --- | --- |
| `capability.json` | The manifest capability that advertises the items form, and the `ability_access.grant` management operation it extends. |
| `list.reply.json` | The `ability_access.list` reply on a paired production phone route, with `grant_items.max` next to `abilities`. |
| `accepted.request.json` | Three items: Calendar, Notes and Reminders. |
| `accepted.confirm.json` | The one `operator.confirm` request sent for the whole batch, naming every ability. Past the 200-character summary limit it counts them instead, as in "Turn on 16 abilities for this Fonso". |
| `accepted.reply.json` | Per-item results in request order, each with its `state`. |
| `invalid-item.request.json` | The same three items with a stale `reach_digest` on Reminders. |
| `invalid-item.reply.json` | The whole batch refused with that item's refusal, its ability named in `detail.ability`. No confirmation was sent and nothing was saved. |
| `declined.request.json` | The same three items. |
| `declined.confirm.json` | The confirmation the operator declined. |
| `declined.reply.json` | The single-form decline refusal; nothing was saved. |
| `partial.request.json` | Three items where only Calendar picks the `live` calendar. |
| `partial.confirm.json` | The confirmation; the `live` calendar disappeared before the operator allowed it. |
| `partial.reply.json` | Calendar refused alone with `ability_changed`, inside its item as `refusal`; Notes and Reminders saved after it. |
| `README.md` | This file. |
| `SHA256SUMS` | SHA-256 of every other file in this directory, including final newlines. |

The `.request.json`, `.confirm.json` and `.reply.json` files contain exact frame
bodies without the frame headers. The final newline is not sent on the wire.
A refusal before the confirmation refuses the whole request; after it, each
item is rechecked and saved on its own, and an `ability_access_changed` notice
is published for each saved item.

## Check or regenerate

Run the drift test from the workspace root to re-derive every exchange and
compare it byte for byte, including the checksum list:

```sh
cargo test --locked -p cerebellum --lib grant_items_samples_match_the_handler
```

To deliberately update the samples, run the same command with
`CEREBELLUM_WRITE_ABILITY_ACCESS_GRANT_ITEMS_VECTORS=1`, then run it without
that variable and review the wire diff. Verify a copied set with
`shasum -a 256 -c SHA256SUMS` from this directory.
