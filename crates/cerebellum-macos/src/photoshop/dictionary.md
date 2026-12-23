# Photoshop's Apple Event codes

Read from the scripting dictionary of Adobe Photoshop 2026, version 27.11.0
(`Contents/Resources/Photoshop.sdef`), on 22 December 2026. Only the codes this
module needs are listed. Photoshop itself wasn't asked: what it really answers
is recorded in an attended run and added below.

The application: identifier `com.adobe.Photoshop`, signed for the team
`JQ525L2MZD`, code requirement `anchor apple generic` with that team.

## Objects

| Name | Code | Type | Remark |
| --- | --- | --- | --- |
| application | `capp` | class | |
| `current document` of the application | `pADc` | document | the front document |
| document | `docu` | class, element of the application | |
| `id` of a document | `ID  ` (two spaces) | integer | unique number |
| `name` of a document | `pnam` | text | |
| `width`, `height` of a document | `Wdth`, `Hght` | real | in the person's ruler unit, not always pixels; read the size from the written file instead |

A document is addressed by its number: class `docu`, key form unique ID
(`formUniqueID`, `ID  `), container the application (null descriptor).

Reading a property uses the standard event `core` / `getd` with the object as
the direct parameter (`----`). The dictionary lists `count` (`core` / `cnte`,
parameter `kocl`) and `exists` (`core` / `doex`), but not `get`, as usual.

## Export

Event class `8BIM`, event ID `Expr`.

| Parameter | Key | Type | Value here |
| --- | --- | --- | --- |
| direct | `----` | document | the document by number |
| `in` | `kfil` | file specification | the new file in the private folder |
| `as` | `fltp` | enumeration `e640` | `e643`, save for web (`e641` is Illustrator paths, the default) |
| `with options` | `FmOp` | export options | a record of class `S4WC`, save for web export options |

No result is declared.

Members of the options record:

| Name | Key | Type | Default in the dictionary |
| --- | --- | --- | --- |
| `web format` | `S4WB` | enumeration `SvFm` | GIF. JPEG is `e006`, PNG is `e013` |
| `png eight` | `S4W2` | boolean | true; false means PNG-24 |
| `quality` | `Qlty` | integer | 60 |
| `transparency` | `Trpc` | boolean | true |
| `with profile` | `S4W9` | boolean | false; true writes the colour profile into the file |
| `interlaced` | `RwOr` | boolean | false |
| `optimized size` | `S4W8` | boolean | true |
| `matte` | `Mtte` | RGB color | colour under transparent pixels, for JPEG |

The defaults matter: GIF, eight-bit PNG and no colour profile. So `web format`,
`png eight` and `with profile` are always sent.

## Commands never sent

`do javascript` (`misc` / `DjxM`), `do action` (`misc` / `DoAc`), `save`
(`PsCS` / `save`) and every command that changes a document or a setting. That
includes `display dialogs` (`AUiL`) and `ruler units` (`Pr25`).

The attended check is the only exception. `desk.rs` sends the first two, and only
a build with the feature `desk-probe` has that file. Its scripts are the files in
the folder `desk`. They take their arguments from `JArg`, a list of text. An
Action's name is the direct parameter, and its set is the parameter `from`.

## Not known yet

Each of these is an assumption until the attended run has confirmed it. The
program for that run is `crates/cerebellum/examples/photoshop_desk_check.rs`:

- the descriptor type Photoshop accepts for `in` (a file URL, `furl`, is the
  first choice);
- whether reading `id` of every document answers as one list of integers;
- the reply when no document is open, when the number doesn't exist, while a
  dialog is open, and for a document mode that save for web doesn't take;
- the error numbers for a full or read-only folder.
