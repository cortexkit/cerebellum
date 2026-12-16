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

Include `parent_scope` only for a linked child. The parent must be the exact
head that the supervisor names for that child, including the parent's own
session number. For a head or an independent automation, omit it. `null` is
not omission. No other fields are accepted at any level. Never retry with a
short reference.

## Response

A successful `Response` frame contains exactly these two fields:

```json
{"private_content":true,"sources":["signed_in_site"]}
```

The ordered, deduplicated sources are `person_browser`, `desktop_app` and
`signed_in_site`. The only negative answer is
`{"private_content":false,"sources":[]}`. It means no marks were found, not
that the caller has permission to send content anywhere.

For a well-formed request whose session or private status cannot be verified,
the result is `true` with all three sources. A malformed request gets a JSON
`Response` such as:

```json
{"outcome":"invalid_request","context":null,"session":null,"detail":{"field":"scope.owner","reason_code":"missing_field"}}
```

`detail.field` identifies the field within `params`, including the tuple name
for a nested field. The reasons are `missing_field`, `unknown_field`,
`wrong_type`, `empty_value` or `invalid_value`. Treat an error, a reply with
`outcome`, a timeout and an undecodable response as private.

## What is checked

1. The supervisor must report each session live and unexpired under the exact
   owner, reference and number. A route with a matching reference is not proof.
   A missing, pending, ended or unrelated parent cannot extend access.
2. The stamp's `agent_id` identifies the person's AI partner (Fonso). For
   each distinct Fonso, the Fonsos and Projects service must confirm there is
   no outstanding transfer of private flags. The checks together have at most
   900 ms, less if the incoming
   call expires sooner.
3. After the checks, the service reads local and imported flags. It includes a
   program's linked head and copies the program's marks to that head, even if
   the program did not open a browser route. An older flag without a complete
   identity can make the answer more restrictive, never authorize an image.
4. Head flags and imported Fonso flags have no expiry. Program and automation
   marks last 24 hours after their last read. A failed write, unreadable store
   or unresolved shutdown marker makes all sources count as private.

The [wire samples](../../crates/cerebellum/tests/vectors/private-content-query-v2/)
include a marked head, an unmarked automation, an unknown owner with the same
reference and number as the head, and an unexpected request field.
