# Examples for replies to an email

`examples.json` says who a reply goes to and what the person is told about the
original email, both read from its headers. Every program that answers an email
for a Fonso gives the results in this file. All people, domains and mail servers
of senders are made up.

The input of an example:

- `headers`: the headers as received, with their line breaks. They may stop
  without an empty line.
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
  answered has `refusal` instead, and no `sign`:
  - `not_one_address`: not exactly one `From` header with exactly one address.
  - `own_address`: the sender is the address the email came to.
  - `not_what_mail_shows`: `shown` is another address than the one in `From`.
  - `unreadable`: the headers or `From` can't be read with certainty.
- `sign`: the first of these that applies, or `null` if none does:
  - `unchecked`: something needed for the answer can't be found out.
  - `not_proven`: the provider didn't write that DMARC passed for the sender.
  - `automatic`: a program or a mailing list sent the email.
  - `answered`: the email was already answered.
- `decided_by`: the header that led to the result, to help with a failing
  example. For the sign `null` it is the result that proved the sender. It is
  `null` where no header decided, also when the provider wrote no result: one
  with another name is ignored.

Only the topmost `Authentication-Results` header with the provider's name
counts. For Gmail that name is `mx.google.com`, for iCloud's DMARC result
`dmarc.icloud.com`.
