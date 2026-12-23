# Ability access grant items v1

These samples show `ability_access.grant` with `params.items`: up to 16
abilities turned on for one agent under a single operator confirmation. A batch
in which no item gives anything new asks for none. The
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
| `accepted.confirm.json` | The one `operator.confirm` request sent for the whole batch, naming every ability. It never counts them instead: see `titles-too-long`. |
| `accepted.reply.json` | Every ability in request order, each with its `state`. |
| `invalid-item.request.json` | The same three items with a stale `reach_digest` on Reminders. |
| `invalid-item.reply.json` | The whole batch refused with that item's refusal, its ability named in `detail.ability`. No confirmation was sent and nothing was saved. |
| `declined.request.json` | The same three items. |
| `declined.confirm.json` | The confirmation the operator declined. |
| `declined.reply.json` | The single-form decline refusal; nothing was saved. |
| `changed.request.json` | Three items where only Calendar picks the `live` calendar. |
| `changed.confirm.json` | The confirmation; the `live` calendar disappeared before the operator allowed it. |
| `changed.reply.json` | The whole batch refused with `ability_changed`, naming Calendar in `detail.ability`. Nothing was saved, Notes and Reminders included. |
| `several-changed.request.json` | Three items where Calendar and Reminders both pick `live`. |
| `several-changed.confirm.json` | The confirmation; `live` disappeared before the operator allowed it. |
| `several-changed.reply.json` | The whole batch refused with the first refused item's refusal and `detail.ability`. `detail.abilities` lists every refused ability in request order: Calendar and Reminders. |
| `titles-too-long.request.json` | Four items: two test packages with titles of 80 characters, the longest allowed, then Calendar and Reminders. |
| `titles-too-long.reply.json` | The whole batch refused before any confirmation, because the 200-character confirmation can't name all four abilities. `detail.max` is how many items from the start of the request fit. |
| `README.md` | This file. |
| `SHA256SUMS` | SHA-256 of every other file in this directory, including final newlines. |

The `.request.json`, `.confirm.json` and `.reply.json` files contain exact frame
bodies without the frame headers. The final newline is not sent on the wire.

## All or nothing

The person verifies the whole list, so a batch saves every listed ability or
none of them, and a refusal always covers the whole request:

- Before the confirmation, checking stops at the first refused item, named in
  `detail.ability`.
- After the confirmation, every item is rechecked before anything is saved. The
  refusal is the first refused item's, in request order, with its
  `detail.ability`. `detail.abilities` is present only when two or more items
  were refused, and lists all of them in request order. They may have been
  refused for different reasons; `outcome` and the rest of the refusal describe
  only the first.
- A batch whose abilities can't all be named in one confirmation is refused
  before the confirmation with the refusal for a wrong number of items, plus
  `detail.max`. Save the first `max` items, then the rest, each part with its own
  confirmation. A batch with no items or more than 16 gets the same refusal
  without `max`.
- A refusal that comes from the grant store itself, such as
  `ability_grants_unavailable`, names no ability.

When every item passes, all grants are saved in one write. One
`ability_access_changed` notice per ability follows, in request order.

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
