# `ck-ability/1` package vectors

Each sample contains one `<sample>/@scope/ability-<name>/` package and an
`expected.json` next to the scope directory, **not** inside the package. A
`valid-*` sample records `package_digest` and `reach_digest`. A refusal records
`field` and `reason`; the error code is always `package_invalid`. Each refusal
changes one rule from a valid package. The integration test also generates the
size vectors in temporary directories, rather than checking in megabytes of
padding, and tests a real symlink on Unix.

## Directory and identity

- `load_dir` takes the leaf package directory. The directory holds exactly
  `ability.json` and `module.wasm`, both regular files. Symlinks and other
  non-regular entries are refused; `entry-link` has a directory named
  `module.wasm` with a tracked file so it survives checkout on all platforms.
- The last two path components joined with `/` must exactly equal the manifest's
  `name`. Directory packages may not use the built-in names
  `@cortexkit/ability-calendar`, `@cortexkit/ability-reminders`,
  `@cortexkit/ability-contacts`, `@cortexkit/ability-messages`, and
  `@cortexkit/ability-mail`. `parse_builtin` takes compiled-in manifest bytes
  without a directory or module.
- `ability.json` is at most 64 KiB; the sum of the two regular file sizes is at
  most 10 MiB. Both limits are inclusive. The 1,000-file limit applies to
  the single-file package format that catalog installs will use; this
  directory format always has exactly two files, so it never reaches it.
- Keep the directory and its entries stable during loading. The parser reads
  each file once and treats WebAssembly as opaque. Hand the returned module
  bytes to the sandbox, not bytes from a second open of the path. There is no
  package reason for malformed or unsupported Wasm.

## Manifest

`ability.json` is UTF-8 JSON with exactly these top-level members:

| Member | Rule |
| --- | --- |
| `format` | The string `ck-ability/1`. |
| `name` | `@scope/ability-<name>`; scope matches `^[a-z0-9][a-z0-9-]{0,63}$`, and the suffix after `ability-` matches `^[a-z0-9][a-z0-9-]{0,55}$`. |
| `version` | SemVer 2.0.0 without build metadata. Pre-release tags are allowed. |
| `title` | A title: text, 1–80 characters (see below). |
| `operations` | An array of 1–64 operation objects. |
| `reach` | An object containing exactly `apps`, `sites`, and `stores`; each is a list and at least one must be non-empty. |
| `platforms` | A non-empty list of unique values from `macos`, `windows`, and `linux`. The parser does not resolve them against the current system. |

Text excludes Unicode 15.1.0 control and format characters (general
  categories Cc and Cf), including the right-to-left override U+202E.
A title also has no white space at either end and shows at least one character:
one made only of white space and invisible characters, such as the blank letter
U+3164, is refused. An invisible character inside a visible title is allowed.
Character limits count Unicode scalar values, not bytes or UTF-16 code units.
Unknown members are refused. Duplicate members at any depth are refused, even
when a different JSON escape spelling is used for the same key. All number
tokens must be integers with magnitude at most 2^53−1; fractions, exponents,
and `-0` are refused even where a parser might normalize them to integers.

Each operation holds exactly `name`, `title`, `summary`, `acts`, `input`, and
`output`. The name is unique in `operations`, at most 48 bytes, and matches
`^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)?$`. The title follows the rule above,
the summary is text of 1–400 characters, and `acts` is a boolean. `input` and
`output` are closed object schemas (see below).

### Reach

- An app has a unique `title` (under the same rule) and at least one of
  `macos: {bundle_id, team_id?}`, `windows: {publisher, exe}`, and
  `linux: {desktop_id}`. Identity fields are text of 1–255 **bytes**. An absent
  `team_id` means no team ID, not any team ID.
- Sites are unique canonical HTTPS origins. No userinfo, path (not even `/`),
  query, or fragment is allowed. The canonical grant origin must equal the
  input; lowercase scheme and host, omit port 443, and write other ports as
  decimal integers from 1 to 65535 without leading zeros. `localhost`,
  `192.0.2.1`, and `example.com:8443` are valid with the `https://` scheme.
  DNS labels are 1–63 bytes of `[a-z0-9-]`, cannot start or end with `-`, and
  the host is at most 253 bytes. Bracketed IPv6 is refused. When the last
  label consists entirely of digits or is `0x` followed by hex digits, the host
  must be four decimal IPv4 octets between 0 and 255 with no leading zeros.
- Stores are unique tokens from `cap/calendar.read@1`, `cap/reminders.read@1`,
  `cap/contacts.read@1`, `cap/messages.read@1`, and `cap/mail.read@1`.

### Schema dialect

Every schema node is checked before any default is validated as a value. The
root of `input` and `output` must have `type: "object"`, not `anyOf`. The root
is depth 1; each step through `properties/*`, `items`, or `anyOf/*` adds one.
Depth 16 is accepted, depth 17 is refused.

- Each typed node has exactly one `type` string from `object`, `array`,
  `string`, `integer`, `boolean`, and `null`. `number` and type arrays are not
  supported. Any node may have `title` and `description`, each text of at most
  400 characters.
- An `anyOf` node has 1–8 branches and no sibling keyword other than `title`
  and `description`. There can be no other `anyOf` anywhere below it.
- An `object` has `properties` (an object of schemas), `required` (a list of
  unique names defined by `properties`), and `additionalProperties: false`.
  All three keywords must be present.
- An `array` requires `items` (a schema), and may have `minItems`, `maxItems`,
  and boolean `uniqueItems`. Either value of `uniqueItems` requires
  `maxItems` ≤ 1000.
- A `string` allows `minLength`, `maxLength`, `x-maxUtf8Bytes`,
  `x-maxSerializedBytes`, and `format: "date"` only.
- An `integer` allows `minimum` and `maximum`. All numeric keyword operands
  must be non-negative integers except `minimum` and `maximum`, which may
  be signed.
- Any typed node may have `enum`, a non-empty array of unique values matching
  that node's type.
- A `default` is permitted only on an optional property of the top-level
  `input` object. The default must validate against that property's schema.
- No other keywords are accepted, including `$ref` and `x-maxWindowMs`, and
  kind-specific keywords cannot appear on other node kinds.

The parser exposes checked input and output schemas, not raw schemas for value
validation. `CheckedSchema::validate` can take a deadline; it checks before
each node and propagates `ability_deadline`, including through an `anyOf`
branch. This is a value-validation error, not a package refusal.

## Refusal precedence

1. Check the directory and its entries: reject a non-directory leaf, then
   unexpected names, then missing or non-regular required entries (`ability.json`
   before `module.wasm`). Check file sizes before reading either file, and cap
   the reads too. Directory refusals use the root pointer.
2. Scan JSON bytes before building any maps. The scan reports the first syntax,
   duplicate-member, or number-token defect it encounters. A duplicate points
   to the member repeated at its second occurrence. The subsequent JSON decode
   keeps serde_json's 128-level whole-document limit: breaking that limit gives
   root `manifest_not_json`, not a schema depth refusal.
3. Check manifest members. Outside schemas, object type is checked before
   unknown members, which precede missing members. The root values are checked
   in this order: format, name syntax, version, title, operations, reach,
   platforms. For directory packages the built-in name check, then the path
   binding check, run only after the manifest passes. For sites, an origin the
   canonicalizer refuses or one whose scheme is not HTTPS is `origin_invalid`;
   otherwise a non-canonical spelling is refused before the host check.
4. Within each schema, the byte-scan checks still take precedence. Check the
   required root type first, then depth at each node. A malformed, nested, or
   extra-sibling `anyOf` is `schema_anyof` unless it already failed the root type
   rule. On a typed node, check type, then `uniqueItems` and other keywords,
   annotation text, enum, and default placement before descending. Check object
   `properties`, `required`, and `additionalProperties` in that order. Validate
   default values after all operation schema nodes have passed their structural
   checks. Inside schemas, aside from byte-scan errors, only `schema_*` reasons
   and `text_control` or `length_out_of_range` for annotations apply.

`field` is an RFC 6901 JSON Pointer. The document root is `""`; escape `~` as
`~0` and `/` as `~1`. Use the enclosing object for a missing member, and the
schema node for a missing keyword. Otherwise the pointer names the offending
member, list position, schema keyword, or schema node if the check is on the
node itself.

### Closed `reason` set

| Reason | Meaning | Example vector |
| --- | --- | --- |
| `entry_missing` | A required directory or file is missing or unreadable. | `entry-missing` |
| `entry_extra` | An unexpected directory entry is present. | `entry-extra` |
| `entry_link` | An entry or leaf directory is of the wrong filesystem kind, including symlinks. | `entry-link` |
| `too_large` | A directory or manifest size limit is exceeded. | Temporary 10 MiB + 1 and 64 KiB + 1 vectors |
| `manifest_not_json` | The manifest cannot be decoded as JSON. | `manifest-not-json` |
| `duplicate_member` | An object repeats a member name. | `duplicate-member` |
| `number_not_integer` | A number token has a fraction or exponent or is `-0`. | `number-fraction` |
| `number_out_of_range` | An integer magnitude exceeds 2^53−1. | `number-positive-out-of-range` |
| `member_unknown` | A member is not allowed in its enclosing object. | `unknown-member` |
| `member_missing` | An object lacks a required member. | `missing-member` |
| `wrong_type` | A manifest member has the wrong JSON type. | `wrong-member-type` |
| `text_control` | Text contains a control or format character, or a title is blank or has white space at either end. | `bidi-control-in-title`, `blank-title` |
| `length_out_of_range` | A text or name length is out of bounds. | `astral-title-81` |
| `count_out_of_range` | A list length is out of bounds. | `platforms-empty-list` |
| `pattern_mismatch` | A package or operation name fails its lexical pattern. | `empty-name-suffix` |
| `not_unique` | A list entry or its unique key repeats. | `duplicate-app-titles` |
| `value_unknown` | A token, platform, or format is not supported. | `platforms-unknown` |
| `version_invalid` | A version is not SemVer without build metadata. | `version-build-metadata` |
| `name_mismatch` | The directory scope or leaf differs from `name`. | `wrong-leaf-directory` |
| `builtin_name` | A directory package uses a reserved built-in name. | `builtin-name` |
| `origin_invalid` | A site is not an allowed HTTPS origin or its host is invalid. | `origin-ipv4-octet` |
| `origin_not_canonical` | An origin spelling differs from its canonical form. | `origin-default-port` |
| `reach_empty` | All three reach lists are empty. | `empty-reach` |
| `schema_keyword` | A keyword is unsupported, misplaced for the type, or missing or malformed where the dialect requires it. A non-array `enum` and a non-boolean, non-object `additionalProperties` also use this reason. | `schema-format-time` |
| `schema_type` | A node lacks a supported type or an input/output root is not a typed object. | `schema-unsupported-type` |
| `schema_items_missing` | An array has no `items` schema. | `schema-items-missing` |
| `schema_not_closed` | An object has missing, true, or schema-valued `additionalProperties` instead of `false`. | `schema-object-open` |
| `schema_required_undeclared` | A `required` name is not in `properties`. | `schema-required-undeclared` |
| `schema_enum_type` | An enum array is empty, repeats a value, or contains a wrong-type value. | `schema-enum-type` |
| `schema_default_invalid` | A correctly placed default fails its schema. | `schema-default-invalid` |
| `schema_default_placement` | A default is not on an optional top-level input property. | `schema-default-nested` |
| `schema_depth` | A schema node lies beyond depth 16. | `schema-depth-17` |
| `schema_anyof` | An `anyOf` has an invalid branch list, is nested, or has forbidden siblings. | `schema-anyof-9-branches` |
| `schema_unique_items` | A `uniqueItems` is misplaced, is not boolean, or lacks a valid `maxItems` ≤ 1000. | `schema-unique-items-no-bound` |

## Digest pins

Both digests are written as `sha256:<lowercase hex>`. Canonical JSON uses
RFC 8785, including UTF-16 object-key order and compact JSON. The allowed
integer tokens have the same serialization in the parser and in RFC 8785.

- **Package:** SHA-256 of the canonical manifest bytes immediately followed by
  the exact module bytes. Built-ins hash only the canonical manifest bytes.
- **Reach:** SHA-256 of the canonical `reach` object after sorting `apps` by
  `title` and `sites` and `stores` by their string values, comparing UTF-8 bytes.

`valid-reach` has `Alpha` (Windows) before `Zulu` (Linux) by title, even though
the canonical JSON object bytes put `Zulu` first. `valid-reordered-keys` has
the same two digests as `valid-reach`; `valid-reordered-reach` reverses each
reach list, keeps the reach digest, and changes the package digest. The pins
are checked against the loader and were calculated independently from the
manifest JSON and the Wasm bytes.

## Publisher Wasm build flags

Build a core Wasm module for `wasm32v1-none`, or compile with
`-C target-cpu=mvp -C target-feature=+mutable-globals,+sign-ext,+bulk-memory`.
The sandbox enables only the original WebAssembly feature set (MVP), plus
mutable globals, sign extension, and bulk memory. It does not support Wasm
components, the WebAssembly System Interface (WASI), or clock imports.

The only permitted import is optional `ck.call(i32, i32, i32, i32) -> i64`.
Export `memory` as a memory, `ck_alloc(i32) -> i32`, and
`ck_invoke(i32, i32, i32, i32) -> i64`. Start functions, multiple or 64-bit
memories, and initial memory above 64 MiB are refused. At most one table is
allowed, with a declared maximum of at most 10,000 elements. Active data and
element segments must fit at instantiation. These are sandbox load checks,
separate from package validation.

When Browser and Computer Use runs an installed ability, its own-browser calls
normally return an `ok` or `error` envelope to the guest. If the browser cannot
start, the host refuses access to the site, or the call runs out of time, the
host stops the invocation and reports the refusal directly to the caller. The
guest cannot catch those refusals or replace their text.

All tracked `module.wasm` files use the same MVP module, shown in `sample.wat`.
It has no imports, a single 64 KiB memory, and returns `{"ok":{}}` at a fixed
address, separate from the allocation space used for the operation and input.
