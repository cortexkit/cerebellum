# Answer uptime (`answer-uptime/v1`)

These are real handler requests and responses with fixed wall-clock and
suspend-inclusive uptime readings. Each `-request.json` is the request body
(`{"method":…, "params":…}`). Each `-reply.json` is a response body framed as
`{"result":…}`. In particular, an answer conflict is a response with
`result.ok: false` and `result.code: "conflict"`, not a transport error.

The paired phone, paired Desktop and local Desktop answer at host uptimes of
123, 456 and 789 whole milliseconds respectively. The injected readings also
contain fractional milliseconds, which are truncated. The wall-clock
`answered_at_ms` is the same on all three. Requester card records (including
those in the `records` arrays from `consent.answers` and `consent.outcomes`)
carry `answered_uptime_ms`; operator replies omit it, including as
`answeredUptimeMs`.

In the table, `{device}` stands for each of `phone`, `paired-desktop` and
`local-desktop`. Each row shows both files unless stated otherwise.

| Files | Contents |
| --- | --- |
| `{device}-filing-{request,reply}.json` | Requester `consent.request` for a generic `consent` card, and its allocated `elicitation_id`. |
| `{device}-answer-{request,reply}.json` | The named operator route's `consent.answer` choosing `allow_once`, and its successful answer with the operator card in `result.elicitation`. |
| `{device}-operator-get-{request,reply}.json` | Operator `consent.get` after answering, and the answered card without uptime. |
| `{device}-requester-get-{request,reply}.json` | Requester `consent.get` after answering, and the answered card with `answered_uptime_ms`. |
| `{device}-requester-await-{request,reply}.json` | Requester `consent.await` with `timeout_ms: 0`, and the answered card with `answered_uptime_ms`. |
| `{device}-requester-answers-{request,reply}.json` | Requester `consent.answers` since the previous cursor (or zero), and the feed with the new answer and its `answered_uptime_ms`. |
| `core-outcomes-{request,reply}.json` | Core `consent.outcomes` since zero, and the feed with all three answers and their `answered_uptime_ms` values. |
| `repeat-answer-{request,reply}.json` | The phone repeats `allow_once` on the first card at a later host uptime; the reply has `result.alreadyAnswered: true`. |
| `repeat-requester-get-{request,reply}.json` | Requester reads the repeated card with `consent.get`; `answered_uptime_ms` is still 123. |
| `conflict-answer-{request,reply}.json` | The phone submits `deny` after `allow_once` settled the first card; the reply has `result.code: "conflict"` and the operator card in `result.elicitation`. |
| `conflict-requester-get-{request,reply}.json` | Requester reads the conflicting card with `consent.get`; `answered_choice_id` is still `allow_once` and `answered_uptime_ms` is still 123. |
| `expired-filing-{request,reply}.json` | Filing with `expires_in_ms: 1`, and the allocated `elicitation_id`. |
| `expired-answer-{request,reply}.json` | Phone attempts `allow_once` at the wall-clock deadline; the conflict reply contains the expired operator card without uptime. |
| `expired-requester-get-{request,reply}.json` | Requester reads the expired card with `consent.get`; it has no `answered_uptime_ms`. |
| `withdrawn-filing-{request,reply}.json` | Filing of the card to withdraw, and its allocated `elicitation_id`. |
| `withdrawn-withdraw-{request,reply}.json` | Requester calls `consent.withdraw`; the withdrawn card has no `answered_uptime_ms`. |
| `withdrawn-requester-get-{request,reply}.json` | Requester reads the withdrawn card with `consent.get`; it still has no `answered_uptime_ms`. |
| `historical-requester-get-{request,reply}.json` | Requester `consent.get` and its reply for an answered JSON record in the old shape, without a stored uptime member. |
| `README.md` | This description and file table. |
| `SHA256SUMS` | SHA-256 of every other file in the set. |

Regenerate with `cargo run -p cingulate-vectors --example generate_answer_uptime_vectors --locked`.
Append `-- --check` to compare with the committed bytes without writing files.
