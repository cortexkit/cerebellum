use crate::apple_events::native::{code, Code, Desc, DIRECT, ENUM, NULL, OBJECT, TYPE};

pub(super) const ACCOUNT: Code = code(b"acct");
pub(super) const FOLDER: Code = code(b"cfol");
pub(super) const NOTE: Code = code(b"note");
pub(super) const NAME: Code = code(b"pnam");
pub(super) const SHARED: Code = code(b"shrd");
pub(super) const LOCKED: Code = code(b"pwpr");
pub(super) const TEXT: Code = code(b"text");
pub(super) const CONTAINER: Code = code(b"cntr");
pub(super) const ID: Code = code(b"ID  ");
pub(super) const CREATED: Code = code(b"ascd");
pub(super) const MODIFIED: Code = code(b"asmo");
pub(super) const SELECTION: Code = code(b"seln");
pub(super) const BODY: Code = code(b"body");

pub(super) fn root() -> Result<Desc, i32> {
    Desc::data(NULL, &[])
}

pub(super) fn named(class: Code, id: &str) -> Result<Desc, i32> {
    Desc::object(class, root()?, ID, Desc::text(id)?)
}

pub(super) fn specifier(desc: &Desc) -> Option<(Code, String)> {
    if desc.kind() != OBJECT || desc.get(code(b"form")).ok()?.as_code(ENUM)? != ID {
        return None;
    }
    Some((
        desc.get(code(b"want")).ok()?.as_code(TYPE)?,
        desc.get(code(b"seld")).ok()?.as_text()?,
    ))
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

pub(super) fn unlocked(folder: &str) -> Result<Desc, i32> {
    let examined = Desc::data(code(b"exmn"), &[])?;
    let matches = Desc::comparison(
        code(b"=   "),
        property(examined, LOCKED)?,
        Desc::boolean(false)?,
    )?;
    Desc::object(NOTE, named(FOLDER, folder)?, code(b"test"), matches)
}

pub(super) fn get(pid: i32, subject: Desc) -> Result<Desc, i32> {
    subject_event(pid, code(b"getd"), subject)
}

pub(super) fn set_selection(pid: i32, ids: &[String]) -> Result<Desc, i32> {
    let notes = ids
        .iter()
        .map(|id| named(NOTE, id))
        .collect::<Result<Vec<_>, _>>()?;
    let mut event = subject_event(pid, code(b"setd"), property(root()?, SELECTION)?)?;
    event.put(code(b"data"), &Desc::list(&notes)?)?;
    Ok(event)
}

pub(super) fn delete(pid: i32, subject: Desc) -> Result<Desc, i32> {
    subject_event(pid, code(b"delo"), subject)
}

pub(super) fn make(pid: i32, class: Code, into: Desc, key: Code, value: &str) -> Result<Desc, i32> {
    let mut event = Desc::event(pid, code(b"core"), code(b"crel"))?;
    event.put(code(b"kocl"), &Desc::tagged(TYPE, class)?)?;
    let mut insertion = Desc::record()?;
    insertion.put(code(b"kobj"), &into)?;
    insertion.put(code(b"kpos"), &Desc::tagged(ENUM, code(b"end "))?)?;
    event.put(code(b"insh"), &insertion.coerce(code(b"insl"))?)?;
    let mut properties = Desc::record()?;
    properties.put(key, &Desc::text(value)?)?;
    event.put(code(b"prdt"), &properties)?;
    Ok(event)
}

fn subject_event(pid: i32, kind: Code, subject: Desc) -> Result<Desc, i32> {
    let mut event = Desc::event(pid, code(b"core"), kind)?;
    event.put(DIRECT, &subject)?;
    Ok(event)
}

pub(super) fn html(text: &str) -> String {
    let mut html = String::new();
    for line in text.split('\n') {
        html.push_str("<div>");
        if line.is_empty() {
            html.push_str("<br>");
        }
        for ch in line.chars() {
            match ch {
                '&' => html.push_str("&amp;"),
                '<' => html.push_str("&lt;"),
                '>' => html.push_str("&gt;"),
                '"' => html.push_str("&quot;"),
                '\'' => html.push_str("&#39;"),
                c => html.push(c),
            }
        }
        html.push_str("</div>");
    }
    html
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_escapes_text_and_keeps_paragraphs() {
        assert!(
            html("A & <b>\n\n😀") == "<div>A &amp; &lt;b&gt;</div><div><br></div><div>😀</div>"
        );
    }

    #[test]
    fn unique_id_specifiers_roundtrip_without_using_the_name() {
        let desc = named(NOTE, "x-coredata://host/ICNote/p11").unwrap();
        assert!(specifier(&desc) == Some((NOTE, "x-coredata://host/ICNote/p11".into())));
    }

    #[test]
    fn range_of_unlocked_notes_is_a_filtered_note_specifier() {
        let desc = unlocked("folder-id").unwrap();
        assert_eq!(desc.get(code(b"want")).unwrap().as_code(TYPE), Some(NOTE));
        assert_eq!(
            desc.get(code(b"form")).unwrap().as_code(ENUM),
            Some(code(b"test"))
        );
        assert!(specifier(&desc.get(code(b"from")).unwrap()) == Some((FOLDER, "folder-id".into())));
    }
}
