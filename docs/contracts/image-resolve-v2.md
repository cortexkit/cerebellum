# `image.resolve`, v2

Model Runner can retrieve the exact PNG, JPEG or WebP that a program received by
handle. Only `reserved:broca` on the `cerebellum` management surface can call
this operation. Other callers get `principal_denied` before a session lookup.

## Request

```json
{
  "method": "image.resolve",
  "params": {
    "handle": "ih11111111111111111111111111111111",
    "scope": {
      "owner": {"kind": "reserved", "module_id": "basal"},
      "ref": "flow/installation/first",
      "scope_epoch": 1
    }
  }
}
```

Use the [same session and linked parent](private-content-query-v2.md#request)
as for `private_content.query`. The only additional field is `handle`, a
required nonempty string. Use the `image_handle` from a browser screenshot or
a desktop `read_state` result. An image ID or snapshot ID cannot replace it.
Programs receive the handle instead of inline pixels. The handle starts with
`ih` followed by 32 random lowercase hexadecimal digits. A capture without a
session stamp or above the size limit has no handle.

## Which images are available

- The stored capture must match the exact owner, reference and session number
  of the request or its linked head. A program may read its own or its head's
  image. A head cannot use that relationship to read a program's image. Neither
  a different owner nor a newer session can inherit the handle.
- The supervisor must confirm each session is live and unexpired and that any
  borrowed head is still the program's linked head. The stamped `agent_id`
  must match the capture. A session without a Fonso can fetch only its own
  image captured without a Fonso. Borrowing requires the same nonempty
  `agent_id` on both stamps.
  A fresh check is required for every fetch. A session ending after the
  supervisor's check may race the reply, but a locally observed end or newer
  session before the final read prevents release.
- Only memory holds the bytes. A conversation ending drops its handles. Each
  expires 15 minutes after capture; fetching never extends the deadline. The
  store evicts oldest first above eight handles per scope or 64 MiB total.

## Response

Success is one binary `Response` frame (`FLAG_BINARY`). Its body is:

```text
u32 big-endian head length | head JSON | encoded image bytes
```

The head has exactly `content_type` (`image/png`, `image/jpeg` or
`image/webp`), `sha256` (64 lowercase hexadecimal digits) and `length` (an
integer). Both the digest and length describe only the following image bytes.
The image is not resized or re-encoded. See the [binary sample](../../crates/cerebellum/tests/vectors/image-resolve-v2/success.bin).

`IMAGE_HANDLE_MAX_BYTES` matches Model Runner's `MAX_REFERENCE_IMAGE_BYTES`:
**4,128,768 bytes**. This leaves 65,536 of the supervisor's 4,194,304 bytes
for the frame header, length and JSON head.

Unknown, expired, evicted, unrelated and unverified handles all return this
same JSON `Response`, without image bytes:

```json
{"outcome":"image_unavailable","context":null,"session":null,"detail":{"field":"handle"}}
```

Do not retry with another identity. Request a fresh picture if needed.
Malformed requests use the same `invalid_request` response as
`private_content.query`. The [wire samples](../../crates/cerebellum/tests/vectors/image-resolve-v2/)
pin both types of refusal and the binary reply.
