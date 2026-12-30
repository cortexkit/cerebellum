//! The requests this module can build. None of them changes a document or
//! brings Photoshop to the front of the other applications. Two change something
//! that the caller has to put back: which document is in front inside Photoshop,
//! and whether Photoshop shows dialogs to programs.

use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use super::{Dialogs, ExportFormat};
use crate::apple_events::native::{code, Code, Desc, DIRECT, ENUM, INTEGER, NULL, TYPE};

const DOCUMENT: Code = code(b"docu");
const CURRENT_DOCUMENT: Code = code(b"pADc");
const ID: Code = code(b"ID  ");
const NAME: Code = code(b"pnam");
const MODE: Code = code(b"OMde");
const BITS_PER_CHANNEL: Code = code(b"DBch");
const PROPERTY: Code = code(b"prop");
const DISPLAY_DIALOGS: Code = code(b"AUiL");
const GET: (Code, Code) = (code(b"core"), code(b"getd"));
const SET: (Code, Code) = (code(b"core"), code(b"setd"));
const NEW_VALUE: Code = code(b"data");

const EXPORT: (Code, Code) = (code(b"8BIM"), code(b"Expr"));
const IN_FILE: Code = code(b"kfil");
const FILE_URL: Code = code(b"furl");
const AS_TYPE: Code = code(b"fltp");
const SAVE_FOR_WEB: Code = code(b"e643");
const WITH_OPTIONS: Code = code(b"FmOp");
const SAVE_FOR_WEB_OPTIONS: Code = code(b"S4WC");
const WEB_FORMAT: Code = code(b"S4WB");
const JPEG: Code = code(b"e006");
const PNG: Code = code(b"e013");
const PNG_EIGHT: Code = code(b"S4W2");
const QUALITY: Code = code(b"Qlty");
const TRANSPARENCY: Code = code(b"Trpc");
const WITH_PROFILE: Code = code(b"S4W9");

/// `paramErr`, macOS's number for an argument that can't be used.
const BAD_ARGUMENT: i32 = -50;

pub(super) enum Request {
    DocumentNumbers,
    CurrentDocument,
    Name {
        document: i32,
    },
    Mode {
        document: i32,
    },
    BitsPerChannel {
        document: i32,
    },
    Export {
        document: i32,
        format: ExportFormat,
        folder: PathBuf,
    },
    Dialogs,
    SetDialogs(Dialogs),
    /// Photoshop has to have this number open. For another one it can show a
    /// window and answer nothing until a person closes it.
    SetCurrentDocument {
        document: i32,
    },
}

/// The code of each value that `display dialogs` can have.
pub(super) const DIALOGS: [(Dialogs, Code); 3] = [
    (Dialogs::Always, code(b"e051")),
    (Dialogs::Errors, code(b"e052")),
    (Dialogs::Never, code(b"Nevr")),
];

pub(super) fn event(pid: i32, request: &Request) -> Result<Desc, i32> {
    let read = |object, field| subject_event(pid, GET, property(object, field)?);
    match request {
        Request::DocumentNumbers => {
            let every = Desc::tagged(code(b"abso"), code(b"all "))?;
            read(Desc::object(DOCUMENT, root()?, code(b"indx"), every)?, ID)
        }
        Request::CurrentDocument => read(property(root()?, CURRENT_DOCUMENT)?, ID),
        Request::Name { document } => read(by_number(*document)?, NAME),
        Request::Mode { document } => read(by_number(*document)?, MODE),
        Request::BitsPerChannel { document } => read(by_number(*document)?, BITS_PER_CHANNEL),
        Request::Export {
            document,
            format,
            folder,
        } => {
            let mut event = subject_event(pid, EXPORT, by_number(*document)?)?;
            let file = file_url(folder, format.file_name())?;
            event.put(IN_FILE, &Desc::data(FILE_URL, file.as_bytes())?)?;
            event.put(AS_TYPE, &Desc::tagged(ENUM, SAVE_FOR_WEB)?)?;
            event.put(WITH_OPTIONS, &options(*format)?)?;
            Ok(event)
        }
        Request::Dialogs => subject_event(pid, GET, property(root()?, DISPLAY_DIALOGS)?),
        Request::SetDialogs(dialogs) => {
            let value = DIALOGS.iter().find(|(value, _)| value == dialogs);
            let (_, value) = value.ok_or(BAD_ARGUMENT)?;
            set(pid, DISPLAY_DIALOGS, &Desc::tagged(ENUM, *value)?)
        }
        Request::SetCurrentDocument { document } => {
            set(pid, CURRENT_DOCUMENT, &by_number(*document)?)
        }
    }
}

fn set(pid: i32, field: Code, value: &Desc) -> Result<Desc, i32> {
    let mut event = subject_event(pid, SET, property(root()?, field)?)?;
    event.put(NEW_VALUE, value)?;
    Ok(event)
}

fn root() -> Result<Desc, i32> {
    Desc::data(NULL, &[])
}

fn property(container: Desc, field: Code) -> Result<Desc, i32> {
    Desc::object(PROPERTY, container, PROPERTY, Desc::tagged(TYPE, field)?)
}

fn by_number(document: i32) -> Result<Desc, i32> {
    if document < 1 {
        return Err(BAD_ARGUMENT);
    }
    let number = Desc::data(INTEGER, &document.to_ne_bytes())?;
    Desc::object(DOCUMENT, root()?, ID, number)
}

fn subject_event(pid: i32, (class, kind): (Code, Code), subject: Desc) -> Result<Desc, i32> {
    let mut event = Desc::event(pid, class, kind)?;
    event.put(DIRECT, &subject)?;
    Ok(event)
}

/// Photoshop's own defaults are GIF, PNG with 256 colours and no colour
/// profile, so those three options are always set.
fn options(format: ExportFormat) -> Result<Desc, i32> {
    let mut options = Desc::record()?;
    let web_format = match format {
        ExportFormat::Png => PNG,
        ExportFormat::Jpeg { .. } => JPEG,
    };
    options.put(WEB_FORMAT, &Desc::tagged(ENUM, web_format)?)?;
    options.put(PNG_EIGHT, &Desc::boolean(false)?)?;
    options.put(WITH_PROFILE, &Desc::boolean(true)?)?;
    match format {
        ExportFormat::Png => options.put(TRANSPARENCY, &Desc::boolean(true)?)?,
        ExportFormat::Jpeg { quality } => {
            if !(1..=100).contains(&quality) {
                return Err(BAD_ARGUMENT);
            }
            let quality = Desc::data(INTEGER, &i32::from(quality).to_ne_bytes())?;
            options.put(QUALITY, &quality)?;
        }
    }
    options.coerce(SAVE_FOR_WEB_OPTIONS)
}

fn file_url(folder: &Path, name: &str) -> Result<String, i32> {
    if !folder.is_absolute() {
        return Err(BAD_ARGUMENT);
    }
    let mut url = "file://".to_owned();
    for byte in folder.join(name).as_os_str().as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'.' | b'_' | b'~' => {
                url.push(char::from(*byte));
            }
            _ => url.push_str(&format!("%{byte:02X}")),
        }
    }
    Ok(url)
}
