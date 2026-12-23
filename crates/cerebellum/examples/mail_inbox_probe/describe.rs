//! Writes the values Mail sends as text for the report of the reply
//! measurement. They come from made-up mail only, so unlike the speed report
//! this one may quote them.

use crate::decode::{int, Reply, Value};

pub fn value(value: &Value) -> String {
    match value {
        Value::Text(text) => format!("{text:?}"),
        Value::Int(number) => number.to_string(),
        Value::Bool(yes) => yes.to_string(),
        Value::Date(seconds) => format!("a date, {seconds} s after 1904"),
        Value::Missing => "missing value".into(),
        Value::Word(word) => format!("'{}'", word.escape_ascii()),
        Value::Other(kind) => format!("a value of type '{}'", kind.escape_ascii()),
        Value::List(items) => {
            let items: Vec<_> = items.iter().map(self::value).collect();
            format!("[{}]", items.join(", "))
        }
    }
}

pub fn four_letters(reply: &Reply) -> Option<[u8; 4]> {
    let word = u32::from_ne_bytes(reply.bytes[..].try_into().ok()?);
    matches!(&reply.kind, b"type" | b"enum").then(|| word.to_be_bytes())
}

/// The id in Mail's answer to `reply` and `make`. Only an outgoing message of
/// the application itself, named by its id, counts.
pub fn outgoing_id(reply: &Reply) -> Option<i32> {
    let [want, form, key, container] = &reply.items[..] else {
        return None;
    };
    (&reply.kind == b"obj "
        && four_letters(want) == Some(*b"bcke")
        && four_letters(form) == Some(*b"ID  ")
        && &container.kind == b"null")
        .then(|| int(&key.value())?.try_into().ok())
        .flatten()
}

/// Any reply as text, also an object that isn't an outgoing message.
pub fn reply(reply: &Reply) -> String {
    match &reply.items[..] {
        [want, form, key, _] if &reply.kind == b"obj " => {
            let word = |part| {
                four_letters(part).map_or("?".into(), |word| word.escape_ascii().to_string())
            };
            format!(
                "an object of class '{}' by '{}' {}",
                word(want),
                word(form),
                value(&key.value())
            )
        }
        _ => value(&reply.value()),
    }
}

/// The properties a record names, with the names of Mail's dictionary where it
/// has one for an outgoing message.
pub fn properties(record: &Reply) -> Option<String> {
    if &record.kind != b"reco" {
        return None;
    }
    let names: Vec<_> = record
        .items
        .iter()
        .map(|entry| {
            let name = match &entry.kind {
                b"sndr" => "sender",
                b"subj" => "subject",
                b"ctnt" => "content",
                b"pvis" => "visible",
                b"tnrg" => "message signature",
                b"ID  " => "id",
                b"htda" => "html content",
                b"htvc" => "vcard path",
                b"pcls" => "class",
                _ => "not in the dictionary",
            };
            format!("'{}' {name}", entry.kind.escape_ascii())
        })
        .collect();
    Some(names.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(kind: &[u8; 4], bytes: &[u8]) -> Reply {
        Reply {
            kind: *kind,
            bytes: bytes.to_vec(),
            items: Vec::new(),
        }
    }

    fn word(kind: &[u8; 4], word: &[u8; 4]) -> Reply {
        item(kind, &u32::from_be_bytes(*word).to_ne_bytes())
    }

    fn object(class: &[u8; 4], form: &[u8; 4], key: Reply, container: Reply) -> Reply {
        Reply {
            kind: *b"obj ",
            bytes: Vec::new(),
            items: vec![word(b"type", class), word(b"enum", form), key, container],
        }
    }

    #[test]
    fn only_an_outgoing_message_by_its_id_gives_an_id() {
        let id = || item(b"long", &13_i32.to_ne_bytes());
        let root = || item(b"null", b"");
        let good = object(b"bcke", b"ID  ", id(), root());
        assert_eq!(outgoing_id(&good), Some(13));
        assert_eq!(reply(&good), "an object of class 'bcke' by 'ID  ' 13");
        for bad in [
            object(b"mssg", b"ID  ", id(), root()),
            object(b"bcke", b"indx", id(), root()),
            object(b"bcke", b"ID  ", item(b"utf8", b"13"), root()),
            object(
                b"bcke",
                b"ID  ",
                id(),
                object(b"mbxp", b"ID  ", id(), root()),
            ),
            id(),
            root(),
        ] {
            assert_eq!(outgoing_id(&bad), None);
        }
    }

    #[test]
    fn values_are_written_on_one_line() {
        let text = |text: &str| item(b"utf8", text.as_bytes());
        let list = Reply {
            kind: *b"list",
            bytes: Vec::new(),
            items: vec![text("a\nü"), item(b"fals", b""), item(b"null", b"")],
        };
        assert_eq!(reply(&list), "[\"a\\nü\", false, missing value]");
        assert_eq!(reply(&word(b"enum", b"dmpt")), "'dmpt'");
        assert_eq!(reply(&item(b"long", &7_i32.to_ne_bytes())), "7");
        assert_eq!(
            reply(&item(b"ldt ", &5_i64.to_ne_bytes())),
            "a date, 5 s after 1904"
        );
        assert_eq!(reply(&item(b"abcd", b"")), "a value of type 'abcd'");
    }

    #[test]
    fn a_record_lists_its_properties_by_name() {
        let entry = |key: &[u8; 4]| Reply {
            kind: *key,
            bytes: Vec::new(),
            items: vec![item(b"null", b"")],
        };
        let record = Reply {
            kind: *b"reco",
            bytes: Vec::new(),
            items: vec![entry(b"subj"), entry(b"abcd")],
        };
        assert_eq!(
            properties(&record).unwrap(),
            "'subj' subject, 'abcd' not in the dictionary"
        );
        assert_eq!(properties(&entry(b"subj")), None);
    }
}
