# "Always allow emails to …" on the Permissions page, for all of a person's computers

Recorded from the real handlers of Browser and Computer Use, for the people who write the
apps. A person says "Always allow" for an address, a domain or anybody, and signs it once.
Then it counts on all of their computers, and the signature is the check.

`email_rules.prepare` says what the person can sign. It stores nothing and asks nobody.
`email_rules.add` takes it back signed. Service Connections has the same two steps
(`rules.prepare` and `rules.add`). The members of a record, `names`, `subject_names`,
`computers` and `publish_accepts` are the same there. Answers and refusals have the form that
the operations for Apple Mail have always had.

Each file holds `{request, reply}`.

| File | What happens |
| --- | --- |
| `prepare-email.json` | Cedar may send email from one account to one address |
| `prepare-email-two-accounts.json` | The same from two accounts to a domain: two rows and two `lines` in one record, so one signature |
| `prepare-stays-here.json` | The person has other computers, but this rule can count on this one only |
| `prepare-only-this-computer.json` | There is no other computer, so nothing has to be said about computers |
| `add-email.json` | The signed permission for the two accounts counts at once |
| `add-email-again.json` | The same request once more, because the first answer got lost |
| `permissions-list.json` | The Permissions page after that. It has the same rows as the reply of `email_rules.add` |
| `add-grant-changed.json` | The request names another account than the person has signed for |
| `add-signer-unknown.json` | This computer doesn't know the phone yet that signed |

## What an app does, in this order

1. **Prepare.** Call `email_rules.prepare` with exactly the parameters of `email_rules.add`
   with `effect: "allow"`, also with `replaces` when the person edits a rule. It refuses what
   `email_rules.add` refuses before its question, with the same words. If the operation is
   unknown, Browser and Computer Use is older: go on with step 5.
2. **Show** the `lines` and the computers in `computers`. One with `name_source: "unknown"`
   has no `name`. Say "another computer" for it.
3. **Sign** the one record with "Verify it's you". `signing` is always `"check"`: a tap is
   never enough for emails. Then call `email_rules.add` with the same parameters and
   `container_b64url`. Normally nothing is asked a second time (see "Editing a rule").
4. **Publish** the container with `fleet.record_publish`, so that the other computers get it.
   Send `subject_names` with it if `publish_accepts` lists them. Do it also after the answer to
   a repeated request.
5. **Without a record,** call `email_rules.add` as before, without a container. The person is
   asked "Verify it's you", and the rule counts on this computer. With
   `reason: "stays_here"`, say beside the button that it counts on this computer only. With
   `reason: "this_computer_only"`, say nothing.

A new permission can be signed for seven days after `email_rules.prepare`.

## The reply of `email_rules.add`

`rules` has one row for each address, in the order of the request. A row has the form of a row
in `permissions.list`, with `fleet`. If a "Don't allow" stands against the permission, the row
has `stopped_by`, and no email goes: the "Don't allow" wins.

Rules of this computer that say the same are removed. A rule that also covers another address
stays.

The same request with the same container can be repeated. The answer is the same, and nothing
is written.

## Editing a rule

The rule in `replaces` is removed after the new permission counts, never before.

If it's a "Don't allow", the signature is enough only when the new permission says yes to
exactly what the person had said no to: the same recipients, and every address of the old rule
is in the request. The old rule also has to be older than the record. In every other case the
person is asked before anything is written, as whenever a "Don't allow" of this computer is
removed. If they say no, nothing changes.

## Refusals

Every refusal in this table except `invalid_request` has a `message` for the person.

| `outcome` | What the app does |
| --- | --- |
| `grant_changed` | The signed permission isn't the one that the request asks for, it was taken away since, or it's too old. Show `message`, then prepare again and show the new `lines` |
| `signer_unknown` | This computer can't check the signature yet. Show `message`, and send the same again later |
| `resync_pending` | This computer still catches up with the others. Show `message`, and send the same again later |
| `state_full` | There is no room for another permission. Show `message` |
| `store_unavailable` | The permission can't be saved now. Show `message`, and send the same again later |
| `invalid_request` with `detail.field: "/container_b64url"` | The container can't be read, isn't for this computer and its group, or wasn't signed with the key that needs "Verify it's you" |
| `save_unconfirmed` | The new permission counts, but the old rule may still be there. Send the same again |

`signer_unknown`, `resync_pending`, `state_full` and `store_unavailable` have
`retryable: true`. After a refusal in this table except the last one, nothing of the container
is kept, and nothing begins to count later by itself. Every other refusal is one that
`email_rules.add` has without a container, too.

## About the recordings

The records are really signed, with made-up keys that stand only in the tests. All names, ids
and addresses are invented, and the clock stood at `1800000000000`. Mail, Connected Devices,
Approvals and Agents and Projects are stand-ins.

A test compares the files byte for byte, and another one checks `SHA256SUMS`. To write them
again on purpose, name an empty directory by its absolute path:

```sh
CEREBELLUM_MAIL_RECORDING_OUTPUT=/tmp/recordings cargo test --locked -p cerebellum --lib the_samples_for_the_apps_are_what_the_handlers_answer
```

Copy the JSON files here, and write the sums in this directory with
`shasum -a 256 README.md *.json > SHA256SUMS`.
