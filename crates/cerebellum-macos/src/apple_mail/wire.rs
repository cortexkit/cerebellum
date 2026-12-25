use super::native::{code, Code, Desc, DIRECT, ENUM, NOT_FOUND, NULL, OBJECT, TYPE};
use super::MailError;

// Mail terminology: /System/Applications/Mail.app/Contents/Resources/Mail.sdef,
// macOS 27.2.1, SHA-256 111b9291c502354106a320f6ba0a7e38ed29f09e443404679fb57778708b0722.
// That dictionary includes CocoaStandard.sdef for the common commands except delete.
pub(super) const ACCOUNT: Code = code(b"mact");
pub(super) const ENABLED: Code = code(b"isac");
pub(super) const ADDRESSES: Code = code(b"emad");
pub(super) const OUTGOING: Code = code(b"bcke");
pub(super) const ID: Code = code(b"ID  ");
pub(super) const SENDER: Code = code(b"sndr");
pub(super) const SUBJECT: Code = code(b"subj");
pub(super) const CONTENT: Code = code(b"ctnt");
pub(super) const NAME: Code = code(b"pnam");
const VISIBLE: Code = code(b"pvis");
/// The class of the person's signatures.
pub(super) const SIGNATURE: Code = code(b"situ");
/// The property of an outgoing message that names one of them.
pub(super) const MESSAGE_SIGNATURE: Code = code(b"tnrg");
pub(super) const ADDRESS: Code = code(b"radd");
pub(super) const TO: Code = code(b"trcp");
pub(super) const CC: Code = code(b"crcp");
pub(super) const BCC: Code = code(b"brcp");
/// The class that the To, Cc and Bcc recipients share.
#[cfg(feature = "desk-probe")]
pub(super) const RECIPIENT: Code = code(b"rcpt");
/// A file attached to an outgoing message. A received mail's attachments are of
/// another class, `attc`, and Mail answers with an error when an outgoing
/// message is asked for those.
pub(super) const ATTACHMENT: Code = code(b"atts");
pub(super) const SAVE: (Code, Code) = (code(b"core"), code(b"save"));
pub(super) const SEND: (Code, Code) = (code(b"emsg"), code(b"send"));
pub(super) const DELETE: (Code, Code) = (code(b"core"), code(b"delo"));

/// The unified inbox. The accounts' own inboxes are the mailboxes in it.
pub(super) const INBOX: Code = code(b"inmb");
/// The drafts of all accounts together.
pub(super) const DRAFTS: Code = code(b"drmb");
pub(super) const MAILBOX: Code = code(b"mbxp");
/// A received message.
pub(super) const MESSAGE: Code = code(b"mssg");
pub(super) const MESSAGE_ID: Code = code(b"meid");
pub(super) const RECEIVED: Code = code(b"rdrc");
pub(super) const JUNK: Code = code(b"isjk");
pub(super) const HEADERS: Code = code(b"alhe");

const CORE: Code = code(b"core");
const CREATE: Code = code(b"crel");
const GET: Code = code(b"getd");
const SET: Code = code(b"setd");
const COUNT: Code = code(b"cnte");
const WITH_DATA: Code = code(b"data");
const WITH_PROPERTIES: Code = code(b"prdt");
const OBJECT_CLASS: Code = code(b"kocl");
const ERROR_NUMBER: Code = code(b"errn");
const CONTAINER: Code = code(b"from");
const FORM: Code = code(b"form");
const WANT: Code = code(b"want");
const KEY: Code = code(b"seld");

pub(super) fn root() -> Result<Desc, i32> {
    Desc::data(NULL, &[])
}

pub(super) fn property(container: Desc, key: Code) -> Result<Desc, i32> {
    Desc::object(
        code(b"prop"),
        container,
        code(b"prop"),
        Desc::tagged(TYPE, key)?,
    )
}

pub(super) fn all(container: Desc, class: Code) -> Result<Desc, i32> {
    Desc::object(
        class,
        container,
        code(b"indx"),
        Desc::tagged(code(b"abso"), code(b"all "))?,
    )
}

pub(super) fn account(id: &str) -> Result<Desc, i32> {
    Desc::object(ACCOUNT, root()?, ID, Desc::text(id)?)
}

pub(super) fn message(id: i32) -> Result<Desc, i32> {
    Desc::object(
        OUTGOING,
        root()?,
        ID,
        Desc::data(super::native::INTEGER, &id.to_ne_bytes())?,
    )
}

/// A signature by its whole name. A position could name one of the person's own
/// signatures as soon as the list changes.
pub(super) fn signature(name: &str) -> Result<Desc, i32> {
    Desc::object(SIGNATURE, root()?, code(b"name"), Desc::text(name)?)
}

pub(super) fn made_message(reply: &Desc) -> Option<i32> {
    // The integer id alone is not enough: only Mail's root outgoing-message
    // specifier by unique id can become a message handle. Never turn a name,
    // position, nested container, or other class in a reply into a target.
    let desc = reply.get(DIRECT).ok()?;
    if desc.kind() != OBJECT
        || desc.get(WANT).ok()?.as_code(TYPE)? != OUTGOING
        || desc.get(FORM).ok()?.as_code(ENUM)? != ID
        || desc.get(CONTAINER).ok()?.fixed_data::<0>(NULL).is_none()
    {
        return None;
    }
    desc.get(KEY).ok()?.as_i32()
}

fn subject_event(pid: i32, class: Code, event: Code, subject: Desc) -> Result<Desc, i32> {
    let mut ae = Desc::event(pid, class, event)?;
    ae.put(DIRECT, &subject)?;
    Ok(ae)
}

pub(super) fn read(pid: i32, subject: Desc) -> Result<Desc, i32> {
    subject_event(pid, CORE, GET, subject)
}

pub(super) fn read_text(pid: i32, subject: Desc) -> Result<Desc, i32> {
    let mut ae = read(pid, subject)?;
    ae.put(code(b"rtyp"), &Desc::tagged(TYPE, code(b"utxt"))?)?;
    Ok(ae)
}

/// The addresses of all recipients of one class that an outgoing message has. A
/// name that Mail shows beside an address isn't in the answer.
pub(super) fn recipient_addresses(pid: i32, id: i32, class: Code) -> Result<Desc, i32> {
    read(pid, property(all(message(id)?, class)?, ADDRESS)?)
}

pub(super) fn count(pid: i32, subject: Desc, class: Code) -> Result<Desc, i32> {
    let mut ae = subject_event(pid, CORE, COUNT, subject)?;
    ae.put(OBJECT_CLASS, &Desc::tagged(TYPE, class)?)?;
    Ok(ae)
}

/// Counts the objects that `subject` names, not what is in them. `each` is the
/// class of objects to count, for an application that needs to be told.
#[cfg(feature = "desk-probe")]
pub(super) fn count_named(pid: i32, subject: Desc, each: Option<Code>) -> Result<Desc, i32> {
    match each {
        Some(class) => count(pid, subject, class),
        None => subject_event(pid, CORE, COUNT, subject),
    }
}

fn create(pid: i32, kind: Code, properties: Desc) -> Result<Desc, i32> {
    let mut ae = Desc::event(pid, CORE, CREATE)?;
    ae.put(OBJECT_CLASS, &Desc::tagged(TYPE, kind)?)?;
    ae.put(WITH_PROPERTIES, &properties)?;
    Ok(ae)
}

pub(super) fn make(pid: i32) -> Result<Desc, i32> {
    let mut properties = Desc::record()?;
    properties.put(VISIBLE, &Desc::boolean(false)?)?;
    create(pid, OUTGOING, properties)
}

pub(super) fn add_to(pid: i32, id: i32, address: &str) -> Result<Desc, i32> {
    let mut properties = Desc::record()?;
    properties.put(ADDRESS, &Desc::text(address)?)?;
    let mut insertion = Desc::record()?;
    insertion.put(code(b"kobj"), &all(message(id)?, TO)?)?;
    insertion.put(code(b"kpos"), &Desc::tagged(ENUM, code(b"end "))?)?;
    let mut ae = create(pid, TO, properties)?;
    ae.put(code(b"insh"), &insertion.coerce(code(b"insl"))?)?;
    Ok(ae)
}

fn set(pid: i32, id: i32, field: Code, value: Desc) -> Result<Desc, i32> {
    let mut ae = subject_event(pid, CORE, SET, property(message(id)?, field)?)?;
    ae.put(WITH_DATA, &value)?;
    Ok(ae)
}

pub(super) fn set_text(pid: i32, id: i32, field: Code, value: &str) -> Result<Desc, i32> {
    set(pid, id, field, Desc::text(value)?)
}

pub(super) fn make_signature(pid: i32, name: &str, content: &str) -> Result<Desc, i32> {
    let mut properties = Desc::record()?;
    properties.put(NAME, &Desc::text(name)?)?;
    properties.put(CONTENT, &Desc::text(content)?)?;
    create(pid, SIGNATURE, properties)
}

pub(super) fn set_message_signature(pid: i32, id: i32, name: &str) -> Result<Desc, i32> {
    set(pid, id, MESSAGE_SIGNATURE, signature(name)?)
}

pub(super) fn delete_signature(pid: i32, name: &str) -> Result<Desc, i32> {
    subject_event(pid, DELETE.0, DELETE.1, signature(name)?)
}

pub(super) fn command(pid: i32, id: i32, (class, event): (Code, Code)) -> Result<Desc, i32> {
    subject_event(pid, class, event, message(id)?)
}

pub(super) fn reply_status(reply: &Desc) -> Result<(), MailError> {
    if reply.kind() != code(b"aevt") {
        return Err(MailError::BadReply);
    }
    match reply.get(ERROR_NUMBER) {
        Err(NOT_FOUND) => Ok(()),
        Ok(number) => match number.as_i32() {
            Some(0) => Ok(()),
            Some(-1728) => Err(MailError::ObjectGone),
            Some(n) => Err(MailError::Reply(n)),
            None => Err(MailError::BadReply),
        },
        Err(_) => Err(MailError::BadReply),
    }
}

pub(super) fn send_confirmed(reply: &Desc) -> bool {
    reply_status(reply).is_ok()
        && reply.get(DIRECT).ok().and_then(|value| value.as_bool()) == Some(true)
}

/// The texts that a question about every object of a class got back. Mail says
/// that it can't find the objects when there is none.
pub(super) fn texts_of_every(reply: Result<Desc, MailError>) -> Result<Vec<String>, MailError> {
    match reply {
        Err(MailError::ObjectGone) => Ok(Vec::new()),
        reply => {
            let list = reply?.get(DIRECT).map_err(|_| MailError::BadReply)?;
            text_list(&list).ok_or(MailError::BadReply)
        }
    }
}

/// The same for whole numbers.
pub(super) fn numbers_of_every(reply: Result<Desc, MailError>) -> Result<Vec<i32>, MailError> {
    match reply {
        Err(MailError::ObjectGone) => Ok(Vec::new()),
        reply => {
            let list = reply?.get(DIRECT).map_err(|_| MailError::BadReply)?;
            let numbers = list
                .items()
                .and_then(|items| items.map(|item| item?.as_i32()).collect());
            numbers.ok_or(MailError::BadReply)
        }
    }
}

/// A text, or `Some(None)` for a value that says there is nothing: AppleScript's
/// `missing value` or an empty descriptor. `None` is an answer of another kind.
pub(super) fn text_or_nothing(desc: &Desc) -> Option<Option<String>> {
    if desc.kind() == NULL || desc.as_code(TYPE) == Some(code(b"msng")) {
        return Some(None);
    }
    desc.as_text().map(Some)
}

pub(super) fn text_list(desc: &Desc) -> Option<Vec<String>> {
    desc.items()?.map(|entry| entry?.as_text()).collect()
}
