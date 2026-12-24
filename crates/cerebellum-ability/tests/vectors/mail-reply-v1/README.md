# Examples for replies to an email

`examples.json` says who a reply goes to and what the person is told about the
original email, both read from its headers. Every program that answers an email
for a Fonso gives the results in this file. All people, domains and mail servers
of senders are made up.

The input of an example:

- `headers`: the headers as received, with their line breaks. They may stop
  without an empty line. `null` when the mail source can't give readable headers
  at all; then `recipient` is given in the example and the check for the
  recipient isn't run.
- `shown`: the sender as Apple Mail shows it. Without Apple Mail, use the sender
  your source of email names. It has to be the address in `From`, compared
  without case in the domain only.
- `own`: the address the email came to.
- `server`: the server name of the account that holds the email. It names the
  provider whose check counts. For Gmail it is `imap.gmail.com`; a program that
  reads only Gmail can skip the examples with another server.
- `answered`: whether the email is known to be answered already, `null` if that
  can't be found out.

The expected result:

- `recipient`: the one address the reply goes to. An example that can't be
  answered has `refusal` instead, and no `signs`:
  - `not_one_address`: not exactly one `From` header with exactly one address.
  - `own_address`: the sender is the address the email came to.
  - `not_what_mail_shows`: `shown` is another address than the one in `From`.
  - `unreadable`: the headers or `From` can't be read with certainty.
- `signs`: every one of these notes that applies, in this order, or `[]` if
  none does. One card shows them together, joined with one space:
  1. `answered`: `answered` is `true`, so the email is known to be answered.
  2. `unchecked`: the headers can't be read or parsed (`headers` is `null` or
     doesn't parse as headers), or `answered` is `null`. Otherwise
     `not_proven`: the check for the sender didn't pass. `unchecked` and
     `not_proven` never stand together, because one says the check couldn't be
     made and the other that it failed.
  3. `automatic`: a header or the part before the `@` of the recipient's address
     says a program or mailing list sent it. It applies only when the headers
     can be read, and can stand beside any of the notes above.
- `decided_by`: one entry for each entry in `signs`, in the same order, to help
  with a failing example; so it is `[]` when `signs` is `[]`. Each entry is the
  name of the header that led to that note, or `null` where no header did:
  - `answered` comes from `answered`, never from a header, so its entry is
    always `null`.
  - `unchecked` has `null`: it comes from `answered` being `null`, or from a
    header block that can't be read as a whole, so no single header decides.
  - `not_proven` has `Authentication-Results` when a result header with the
    provider's own name was found and didn't prove the sender, and `null`
    when the provider wrote no result of its own (an unknown provider, or only
    result headers under other names, which are ignored).
  - `automatic` names the header that says it is automatic. When several do, it
    names the first in this order: `Auto-Submitted`, `Precedence`, `List-Id`,
    `List-Post`, `List-Unsubscribe`, `Return-Path`. It is `From` when only the
    sender's name before the `@` said so.

  An example with `refusal` has no `signs`, and its `decided_by` is `["From"]`
  when a `From` header led to the refusal, or `[]` when no header decided (a
  line that is no header, or a header name cut short).

A sender can write `Authentication-Results` headers too, and a provider doesn't
always write or remove one. So a result counts only under these conditions:

- The provider's name stands on exactly one `Authentication-Results` header of
  the email. For Gmail that name is `mx.google.com`, for iCloud's DMARC result
  `dmarc.icloud.com`. Any second one means `not_proven`, and so does a header
  whose server name can't be read, because it could be one.
- For iCloud, exactly one header named `dkim-verifier.icloud.com` and exactly
  one named `spf.icloud.com` stand in the email, both below the DMARC result.
  iCloud makes these checks first, and each header is added above the earlier
  ones. A result that the sender wrote stands below all of iCloud's own.

These conditions don't recognize forged results in an email to which the
provider added none at all, such as one moved there from another account.

An account at any other provider has no known result name,
so the check for its sender never passes: its emails get `not_proven` (beside
`answered` if they were answered) unless `unchecked` applies to them.
