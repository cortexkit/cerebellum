# Notes

Read notes in the folders the person picked on their Mac. A pick does not include subfolders. Locked notes and notes in Recently Deleted are not available. This ability cannot change notes.

Browser and Computer Use needs permission to control Notes. Plain text is available without the Mac's Accessibility permission; reading checklist state needs it.

- `notes.folders_list({})` lists the picked folders. Use a folder's `id` for `notes.notes_list({folder: id})`.
- `notes.notes_list({folder: id, query: "shopping"})` searches titles and text without matching case or accents. It returns summaries, newest change first. Use `changed_since_ms` to restrict the list to notes changed at or after a time in Unix milliseconds.
- `notes.notes_get({id})` reads one note. When `ticks` is `read`, `[ ]` and `[x]` are checklist items. When `ticks` is `not_read`, the note is plain text: do not infer checklist state from it. Tables and attachments are marked when Notes can show their structure. Attachment contents are not available.

For a list, pass `next_cursor` back as `cursor` with the same filters to read the next page. `left_out` counts locked notes, when reported, and `truncated` names shortened fields.
