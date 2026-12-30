## Changes

These operations work only if the person also allows changes for Contacts in
your settings in Alfonso. Being allowed to read isn't enough.

### `tools.contacts.contacts_create` (action `contacts.create`)
Input: `group` (an id from `groups.list`, also for an account) and `fields`:
`given_name`, `family_name`, `organization` (at least one of these three),
`phones` and `emails` (lists of `{label, value}`), `addresses` (a list of
`{label, street, city, region, postal_code, country}`). Give every member of an
entry. `label` can be null, and an unknown part of an address is `""`.

### `tools.contacts.contacts_edit` (action `contacts.edit`)
Input: `group`, `id`, `revision` and `fields` with only the members to change.
`null` clears a name. A list you give replaces the whole old list. Reads don't
return addresses, so give `addresses` only to replace all of them.

### `tools.contacts.contacts_delete` (action `contacts.delete`)
Input: `group`, `id` and `revision`. It removes the contact from its account and
from all its groups, not only from this one.

### Read first
Read a contact with `contacts.list` or `contacts.get` before you edit or delete
it, and pass one of its `groups`, its `id` and its `revision` from that reply. A
read from before the person allowed changes doesn't count. If the contact's
`truncated` isn't empty, read it with `contacts.get`. A contact without a
`revision`, or one that is still cut there, can't be changed here: the person
has to change it in the app.

### What asks the person
Every change asks the person first, unless they chose to always allow this kind
of change in this one group or account. Deleting a contact always asks, and so
does every change to a contact in more than one group.

### Only in the app
`contact_out_of_scope` (the contact is also in a group the person didn't pick,
or is linked to a contact outside your groups, or that isn't known),
`content_would_be_lost` (part of an address can't be kept, or no name would
remain) and `item_unverifiable` (something about it can't be checked): nothing
was changed, and it can't be done here. Tell the person to make the change in
the app.
