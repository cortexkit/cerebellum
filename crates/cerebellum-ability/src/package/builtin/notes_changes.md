
## Changes

The person has to turn on “It can make changes” for Notes. A change asks for
approval unless the person always allows that kind of change in that folder.
Shared notes and folders always ask, including when sharing is unknown.
Deleting a note always asks.

### `tools.notes.notes_create` (action `notes.create`)
Input: `folder`, `fields: { title, body }`. The first line is the title.
`body` may be left out.

### `tools.notes.notes_append` (action `notes.append`)
Input: `folder`, `id`, `revision`, `text`. Adds text on a new line at the end,
continuing a list if the note ends with one. A successful append can say
`added_as: "list_item"` or `"unticked_item"`; plain text has no `added_as`.

### `tools.notes.notes_edit` (action `notes.edit`)
Input: `folder`, `id`, `revision`, `old_text`, `new_text`. An empty `new_text`
removes the passage. Replacing words on the first line changes the title.
Notes changes only the matched passage.

### `tools.notes.notes_delete` (action `notes.delete`)
Input: `folder`, `id`, `revision`. Notes keeps it in Recently Deleted for up to
30 days.

Read `notes.get` for the `id` and `revision` before changing an existing note.
Use `ticks: "read"` for append or edit. A revision from `ticks: "not_read"`
works for delete only. A successful create gives a revision without ticks;
read the created note before appending or editing it.

For `old_text`, copy the words, not the marks at the start of list items or
the table or attachment placeholders. If the words appear more than once,
include nearby words to make the passage unique. If a replacement crosses
different styles, change the parts one by one. You can't replace a table or
attachment. In new text, `[ ] `, `[x] ` and `- ` are just text; they don't
create or tick a checklist item. A Fonso can't tick items.

For example, to insert milk after a checklist item that says `Bread`:

```js
const { item } = await tools.notes.notes_get({ id: noteId });
if (item.ticks === "read") {
  await tools.notes.notes_edit({ folder: item.folder, id: item.id,
    revision: item.revision, old_text: "Bread", new_text: "Bread\nMilk" });
}
```

If the note wasn't available in the Notes window (`notes_in_use`,
`note_not_shown`, a locked screen, or missing control permission), wait until
it is available before reading again. If Notes didn't answer, wait before
reading or listing again.

On a Mac, Notes needs Automation permission for Browser and Computer Use to
control Notes. Reading list marks or changing existing text also needs that
module's Accessibility permission.

If the change is refused with `text_not_found` or `text_not_unique`, choose
words that occur exactly once. `text_has_marks` means to leave out the list
marks. With `mixed_formatting` or `over_attachment`, replace the separate
parts instead. With `ticks_not_read`, read the note again with its ticks.
With `notes_unresponsive`, wait for Notes before reading or listing again.
