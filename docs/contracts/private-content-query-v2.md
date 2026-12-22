# `private_content.query`, v2

Before a model call, Model Runner asks Browser and Computer Use whether a
session has received private content. An unknown session, an incomplete move
or a failed lookup must never be treated as permission to share content.

Only `reserved:broca` can make this request, on the management surface of
`cerebellum`. The same route permits [image.resolve](image-resolve-v2.md).
Caller identity comes from the supervisor, never from a request field. A
caller outside this boundary gets a route error (`principal_denied`).

## Request

```json
{
  "method": "private_content.query",
  "params": {
    "scope": {
      "owner": {"kind": "reserved", "module_id": "prefrontal"},
      "ref": "program-1",
      "scope_epoch": 3
    },
    "parent_scope": {
      "owner": {"kind": "reserved", "module_id": "prefrontal"},
      "ref": "conversation-1",
      "scope_epoch": 7
    }
  }
}
```

`scope` is required. Each identity is a `subc_protocol::scope::ScopeParent`:
a reserved module owner, its nonempty opaque reference, and its unsigned
64-bit session number. Zero is valid. Copy the identities from the supervisor's
stamp. The module carrying the call is not necessarily the owner.

Include `parent_scope` for a linked program. The supervisor must name that
exact head, including its session number, and confirm the same nonempty
`agent_id` on both sessions. For a head or an automation, omit `parent_scope`.
An automation can have a parent for attribution but never borrows its access
or shares its flags. `null` is not omission. No other fields are accepted at
any level. Never retry with `ref` alone: it can identify a different session
without `owner` and `scope_epoch`.

## Response

A successful `Response` frame contains exactly these two fields:

```json
{"private_content":true,"sources":["signed_in_site"]}
```

The ordered, deduplicated sources are `person_browser`, `desktop_app` and
`signed_in_site`. The only negative answer is
`{"private_content":false,"sources":[]}`. It means no marks were found, not
that the caller has permission to send content anywhere.

`desktop_app` covers content from the person's own apps: what Computer Use
returns, and every successful answer from their calendar, reminders, contacts,
mail or messages. An empty answer counts, as does a list of calendars or
conversations. An installed ability that receives such an answer marks its
session even if its own reply is empty or it then fails.

For a well-formed request whose session or private status cannot be verified,
the result is `true` with all three sources, with one exception. If the check
reaches its deadline after a restart while waiting for the session owner to
sync again, the service sends this `Response`:

```json
{"outcome":"session_unverified","context":null,"session":null,"detail":{"retry":true}}
```

If the model call needs fresh permission, stop the call and retry the check
rather than asking for access. Older callers that treat any reply with an
`outcome` as private still handle the content safely.

This answer is distinguishable on purpose, so the caller can retry instead of
asking: session verification was still waiting for an owner to sync at the
deadline. It does not confirm that either session is live, that local routes
agree on the agent's identity, or that a transfer of private flags has arrived.
It grants nothing and carries no flags. A later check can return any answer.

A malformed request gets a JSON `Response` such as:

```json
{"outcome":"invalid_request","context":null,"session":null,"detail":{"field":"scope.owner","reason_code":"missing_field"}}
```

`detail.field` identifies the field within `params`, including the tuple name
for a nested field. The reasons are `missing_field`, `unknown_field`,
`wrong_type`, `empty_value` or `invalid_value`. Treat an error, a reply with
`outcome`, a timeout and an undecodable response as private.

## What is checked

These are checks for reading flags, not checks that a `session_unverified`
reply has passed. An owner resync deadline ends verification before the service
checks local route attribution, transfer state or flags.

1. The supervisor must report each session live and unexpired under the exact
   owner, reference and number. A route with a matching reference is not proof.
   A missing, pending, ended or unrelated parent cannot extend access.
2. The stamp's `agent_id` identifies the person's AI partner (Fonso). Fonsos
   and Projects must confirm there is no outstanding transfer of private flags
   for that Fonso. Without an ID the answer is private. The checks together
   have at most 900 ms, less if the incoming call expires sooner.
3. After the checks, the service reads local and imported flags. It includes a
   program's linked head and copies the program's marks to that head, even if
   the program did not open a browser route. An older flag without a complete
   identity can make the answer more restrictive, never authorize an image.
4. Saved head flags and imported Fonso flags do not expire. Program and
   automation flags expire 24 hours after the last recorded read. Repeated
   reads update memory immediately but can share a disk write for up to an
   hour. After a clean restart, the last saved timestamp applies, so a flag
   can expire up to an hour earlier than it would without the restart.

A failed write or unreadable store makes every source count as private until
the service recovers. If the service starts with a marker from an unclean
shutdown, it treats every source as private for at least 24 hours from that
start. Repeated clean restarts during this interval can extend it. Each
successor uses the later of the inherited end time and 24 hours after the
previous process started. The marker does not recover a lost write: after
the interval, only flags that reached disk or were recorded again still apply.

Older builds sent answers from the person's calendar, reminders, contacts, mail
and messages without setting a flag. When this build starts, it reads their
entries in the browser journal and sets the missing flags. An entry that proves
the session flags that session. One that proves only the Fonso flags every
session of that Fonso, permanently. The journal records when this is done, so a
later start handles only what an older build has read since. Until then, and
while the journal can't be read, every source counts as private. Reads whose
entries have been rotated out of the journal or purged from it can't be flagged.

## Reading and saving older files

Opening a file does not convert it. The first save that includes an exact
session flag writes version 4. The service keeps older flags separate from
exact session flags, even when both have the same reference. Older imports
stored per-agent flags in version 3 of the marks file. Current imports
activate these flags in the separate agent-data checkpoint and do not write
the marks file.

Neither this build nor its rollback reader lowers the document version or
the minimum recorded in `format-floor.json`. The rollback reader writes
version 4 only if the existing document or the recorded minimum requires it.
Both builds refuse to write above version 4.

The service records the minimum before replacing the file. An interrupted
write can therefore leave version 3 data, or no file, with a minimum of 4.
The next save uses version 4 in either case.

The [wire samples](../../crates/cerebellum/tests/vectors/private-content-query-v2/)
include a marked head, an unmarked automation, an unknown owner with the same
reference and number as the head, and an unexpected request field.
