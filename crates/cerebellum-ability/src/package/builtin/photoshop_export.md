# Photoshop export

Use the `photoshop_export` ability with Photoshop already open.

- `documents` takes `{}` and lists up to 50 open Photoshop documents with their `id`, `name` and whether each is in front (`front`). `more` is true if Photoshop had more than 50 open documents. List again after Photoshop restarts; it can reuse an old document ID for a different document.
- `export` takes a `document` ID from that list and `format` (`png` or `jpeg`). JPEG accepts a `quality` from 1 to 100 and defaults to 80. An optional `name` sets the file name without an image extension or path separators. Otherwise the file name comes from the document's name.

Export saves a picture in Pictures › Alfonso without changing the picture in the open document or its file, and without replacing an existing file. Photoshop can still count the document as changed and ask whether to save it when somebody closes it; tell the person if that matters. On success, you can hand on the full path returned in `file`. If the result has `status: uncertain` or the call outcome is unknown, look in Pictures › Alfonso before exporting again.
