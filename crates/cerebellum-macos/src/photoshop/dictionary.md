# Photoshop's Apple Event codes

Read from the scripting dictionary of Adobe Photoshop 2026, version 27.11.0
(`Contents/Resources/Photoshop.sdef`), on 22 and 23 December 2026. Only the codes
this module needs are listed. What Photoshop itself answered is under "Measured".
It comes from the attended check: a person starts it on a Mac where Photoshop is
running, and it asks that Photoshop. The program is
`crates/cerebellum/examples/photoshop_desk_check.rs`.

The application: identifier `com.adobe.Photoshop`, signed for the team
`JQ525L2MZD`, code requirement `anchor apple generic` with that team.

## Objects

| Name | Code | Type | Remark |
| --- | --- | --- | --- |
| application | `capp` | class | |
| `current document` of the application | `pADc` | document | the front document; it can be set |
| `display dialogs` of the application | `AUiL` | enumeration `e050` | `always` is `e051`, `error dialogs` is `e052`, `never` is `Nevr`; it can be set |
| document | `docu` | class, element of the application | |
| `id` of a document | `ID  ` (two spaces) | integer | unique number |
| `name` of a document | `pnam` | text | |
| `mode` of a document | `OMde` | enumeration `e080` | bitmap `e085`, CMYK `e083`, duotone `e088`, grayscale `e081`, indexed color `e086`, Lab `e084`, multichannel `e087`, RGB `e082` |
| `bits per channel` of a document | `DBch` | enumeration `e815` | one `One ` (trailing space), eight `Eigt`, sixteen `STen`, thirty-two `Tty2` |
| `width`, `height` of a document | `Wdth`, `Hght` | real | in the person's ruler unit, not always pixels; read the size from the written file instead |

A document is addressed by its number: class `docu`, key form unique ID
(`formUniqueID`, `ID  `), container the application (null descriptor).

Reading a property uses the standard event `core` / `getd` with the object as
the direct parameter (`----`). The dictionary lists `count` (`core` / `cnte`,
parameter `kocl`) and `exists` (`core` / `doex`), but not `get`, as usual.

Changing a property uses `core` / `setd` with the property as the direct parameter
and the new value in `data`. The new current document is a document by its number.
Only the two properties in the table are ever set, and the caller puts both back.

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
includes `ruler units` (`Pr25`). `display dialogs` is the one setting that an export
changes and puts back.

Only the attended check sends the first two. `desk.rs` does that, and only a build
with the feature `desk-probe` has that file. Its scripts are the files in the
folder `desk`. They take their arguments from `JArg`, a list of text. An
Action's name is the direct parameter, and its set is the parameter `from`.

## Measured

Photoshop 2026 answered this on 23 December 2026. Unless it says otherwise,
`display dialogs` was `error dialogs`.

- A file URL (`furl`) is accepted for `in`. The numbers of all documents are one
  list of integers.
- Only the document in front inside Photoshop can be exported. For another one the
  answer is 8100 at once, without a window.
- The current document can be set while Photoshop is in the background, and
  Photoshop stays there. That took 170 to 270 ms, and an export 180 ms.
- Setting the current document to a number that isn't open opened a window, and
  nothing was answered until a person closed it.
- An error of an export opens a window too. A folder that can't be written gave
  8007 after a person closed the window, and a folder that doesn't exist gave -120.
- With `never`, a set or an Action that doesn't exist gave 8800 at once and no
  window. A step of an Action that stops for a person still opens its window.
- The name of a document that isn't open gave 8800. Without any open document,
  each read gave -1728.
- -1744 means that macOS would have to ask the person first.
- While a window is open, Photoshop answers nothing. Requests whose sender has
  given up by then are still carried out after the window is closed.
- An existing file is replaced without a question.

## Not known yet

The attended check still has to find out:

- what an export answers with `never` for a read-only folder and a full disk, and
  what setting the current document answers for a number that isn't open;
- the reply while a person has a dialog open;
- the reply for a document mode that save for web doesn't take.
