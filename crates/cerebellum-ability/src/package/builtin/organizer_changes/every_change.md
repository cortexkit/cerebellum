
### The reply
- `status: "done"`, with the `id` and, except after a delete, the new
  `revision`. Use both for the next change; you don't have to read again. The
  change was saved on this computer. That it reached the person's other devices
  isn't confirmed.
- `status: "uncertain"`: the change may or may not have been saved. Never repeat
  it without looking. Read the item again first. After a create there is no
  `id`, so look for the item in the list. After a delete, check whether the item
  is still there.

### Refusals
Like other errors, a refusal throws. With each of these codes, and the ones
above, nothing was changed. To try again, use a new call key, because the old
one only repeats the refusal:

- `writes_not_allowed`: the person doesn't allow changes. Don't try again. Tell
  them that the setting is with this ability in your settings in Alfonso.
- `changes_unavailable`: this computer can't confirm what the person allows.
  Don't try again. The person can check the same setting.
- `call_key_required`: changes aren't possible from this program.
- `read_required`: read the item, then use the `revision` from that reply.
- `read_incomplete`: the item was cut. Read that one item with `get`.
- `item_changed`: read again, then try with what you read now.
- `item_not_found`: list the items again.
- `place_unavailable`: the person didn't pick this place, it can only be read,
  or it can't be told apart from another. Don't try again.
- `preview_too_large`: make a smaller change.
- `approval_changed`: what the person always allows changed while they were
  being asked. Call again.
- `declined`, `withdrawn`, `cancelled`: the person said no, the permission
  ended, or the call was stopped. Don't try again unless the person asks.
- `expired`, `consent_unavailable`: nobody answered in time, or the person
  couldn't be asked.
- `helper_unavailable`: try again in a few seconds.
- `not_saved`: the app's data store refused it. Don't repeat it unchanged.

### Sending a change again
Every change runs under a call key. If you call `ability_use` directly, that is
`call_key` on the request envelope: use a new one for each change. While the key
is remembered, sending the change again with it never runs the change a second
time. You get the first reply again or an error. For a key that was used for
exactly this change and nothing else, the error means:

- `call_result_not_retained` with one of the refusal codes above: nothing was
  changed. With `unrecorded`: the change was answered as made.
- `call_outcome_unknown`: the change may have been made.

Read again before any new change. For a key that may have been used for another
call, such as a read, these errors say nothing about the change.

A key is remembered for at most 48 hours, and less on a busy computer. After
that, sending the change again is a new change and can run a second time. So
read the item first, or list the items if you were creating one.
