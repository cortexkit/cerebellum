//! Turns the values Mail sends into ids, dates and address lists.
//!
//! Errors describe the shape of a reply and never quote it.

/// A reply value as it came over: its four-letter type with its bytes, or with
/// its items when it is a list.
pub struct Reply {
    pub kind: [u8; 4],
    pub bytes: Vec<u8>,
    pub items: Vec<Reply>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Text(String),
    Int(i64),
    Bool(bool),
    /// Seconds since 1904 in local time.
    Date(i64),
    Missing,
    /// One word of a fixed list, as its four letters.
    Word([u8; 4]),
    List(Vec<Value>),
    /// A type this probe doesn't expect, or bytes that don't fit their type.
    Other([u8; 4]),
}

impl Reply {
    pub fn value(&self) -> Value {
        let known = match &self.kind {
            b"list" => Some(Value::List(self.items.iter().map(Reply::value).collect())),
            b"utf8" => String::from_utf8(self.bytes.clone()).ok().map(Value::Text),
            b"utxt" | b"ut16" => utf16(&self.bytes).map(Value::Text),
            // Mac OS Roman agrees with ASCII, and the rest isn't measured.
            b"TEXT" => Some(Value::Text(
                String::from_utf8_lossy(&self.bytes).into_owned(),
            )),
            b"long" => number(&self.bytes, i32::from_ne_bytes).map(|n| Value::Int(n.into())),
            b"shor" => number(&self.bytes, i16::from_ne_bytes).map(|n| Value::Int(n.into())),
            b"comp" => number(&self.bytes, i64::from_ne_bytes).map(Value::Int),
            b"ldt " => number(&self.bytes, i64::from_ne_bytes).map(Value::Date),
            b"true" => Some(Value::Bool(true)),
            b"fals" => Some(Value::Bool(false)),
            b"bool" => match self.bytes[..] {
                [0] => Some(Value::Bool(false)),
                [1] => Some(Value::Bool(true)),
                _ => None,
            },
            b"null" => Some(Value::Missing),
            b"enum" => {
                number(&self.bytes, u32::from_ne_bytes).map(|word| Value::Word(word.to_be_bytes()))
            }
            b"type" => (number(&self.bytes, u32::from_ne_bytes)
                == Some(u32::from_be_bytes(*b"msng")))
            .then_some(Value::Missing),
            _ => None,
        };
        known.unwrap_or(Value::Other(self.kind))
    }
}

fn number<T, const N: usize>(bytes: &[u8], read: fn([u8; N]) -> T) -> Option<T> {
    bytes.try_into().ok().map(read)
}

/// UTF-16 in this computer's byte order unless a byte order mark says otherwise.
fn utf16(bytes: &[u8]) -> Option<String> {
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let (bytes, big) = match bytes {
        [0xFE, 0xFF, rest @ ..] => (rest, true),
        [0xFF, 0xFE, rest @ ..] => (rest, false),
        _ => (bytes, cfg!(target_endian = "big")),
    };
    let units = bytes.as_chunks::<2>().0.iter().map(|pair| {
        if big {
            u16::from_be_bytes(*pair)
        } else {
            u16::from_le_bytes(*pair)
        }
    });
    char::decode_utf16(units).collect::<Result<_, _>>().ok()
}

/// What kind of value this is, for an error or a note. It never holds content.
pub fn shape(value: &Value) -> String {
    match value {
        Value::Text(_) => "a text".into(),
        Value::Int(_) => "a number".into(),
        Value::Bool(_) => "a yes or no".into(),
        Value::Date(_) => "a date".into(),
        Value::Missing => "a missing value".into(),
        Value::Word(_) => "a word of a fixed list".into(),
        Value::Other(kind) => format!("a value of type '{}'", kind.escape_ascii()),
        Value::List(items) => match items.first() {
            None => "an empty list".into(),
            Some(Value::List(_)) => format!("a list of {} lists", items.len()),
            Some(first) => format!("a list of {} starting with {}", items.len(), shape(first)),
        },
    }
}

/// One entry for each of `mails` mails.
fn column<T>(
    value: &Value,
    mails: usize,
    read: impl Fn(&Value) -> Option<T>,
) -> Result<Vec<T>, String> {
    let wrong = || format!("expected {mails} entries, got {}", shape(value));
    let Value::List(items) = value else {
        return Err(wrong());
    };
    if items.len() != mails {
        return Err(wrong());
    }
    items.iter().map(read).collect::<Option<_>>().ok_or(wrong())
}

pub fn text(value: &Value) -> Option<String> {
    match value {
        Value::Text(text) => Some(text.clone()),
        _ => None,
    }
}

pub fn int(value: &Value) -> Option<i64> {
    match value {
        Value::Int(number) => Some(*number),
        _ => None,
    }
}

fn mail_id(value: &Value) -> Option<i32> {
    int(value).and_then(|id| id.try_into().ok())
}

fn date(value: &Value) -> Option<i64> {
    match value {
        Value::Date(date) => Some(*date),
        _ => None,
    }
}

fn yes_or_no(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(value) => Some(*value),
        _ => None,
    }
}

pub fn texts(value: &Value, mails: usize) -> Result<Vec<String>, String> {
    column(value, mails, text)
}

pub fn mail_ids(value: &Value, mails: usize) -> Result<Vec<i32>, String> {
    column(value, mails, mail_id)
}

pub fn dates(value: &Value, mails: usize) -> Result<Vec<i64>, String> {
    column(value, mails, date)
}

pub fn yes_or_nos(value: &Value, mails: usize) -> Result<Vec<bool>, String> {
    column(value, mails, yes_or_no)
}

/// The recipients of one mail. A mail without any answers with an empty list
/// or a missing value.
pub fn addresses(value: &Value) -> Option<Vec<String>> {
    match value {
        Value::Missing => Some(Vec::new()),
        Value::List(items) => items.iter().map(text).collect(),
        _ => None,
    }
}

/// The recipients of each mail. A flat list of addresses is an error even when
/// its length fits by chance, because nothing says which mail each belongs to.
pub fn address_lists(value: &Value, mails: usize) -> Result<Vec<Vec<String>>, String> {
    column(value, mails, addresses)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(kind: &[u8; 4], bytes: &[u8]) -> Reply {
        Reply {
            kind: *kind,
            bytes: bytes.to_vec(),
            items: Vec::new(),
        }
    }

    fn list(items: Vec<Reply>) -> Reply {
        Reply {
            kind: *b"list",
            bytes: Vec::new(),
            items,
        }
    }

    fn address(text: &str) -> Reply {
        let units: Vec<u8> = text.encode_utf16().flat_map(u16::to_ne_bytes).collect();
        reply(b"utxt", &units)
    }

    #[test]
    fn values_decode_by_their_type() {
        assert_eq!(address("Zoë 🧪").value(), Value::Text("Zoë 🧪".into()));
        let marked = reply(b"ut16", &[0xFE, 0xFF, 0, b'A']);
        assert_eq!(marked.value(), Value::Text("A".into()));
        assert_eq!(reply(b"utf8", b"abc").value(), Value::Text("abc".into()));
        assert_eq!(
            reply(b"long", &(-5_i32).to_ne_bytes()).value(),
            Value::Int(-5)
        );
        assert_eq!(
            reply(b"ldt ", &3_900_000_000_i64.to_ne_bytes()).value(),
            Value::Date(3_900_000_000)
        );
        assert_eq!(reply(b"true", b"").value(), Value::Bool(true));
        assert_eq!(reply(b"bool", &[0]).value(), Value::Bool(false));
        let plain = u32::from_be_bytes(*b"dmpt").to_ne_bytes();
        assert_eq!(reply(b"enum", &plain).value(), Value::Word(*b"dmpt"));
        let missing = u32::from_be_bytes(*b"msng").to_ne_bytes();
        assert_eq!(reply(b"type", &missing).value(), Value::Missing);
    }

    #[test]
    fn bytes_that_do_not_fit_their_type_are_not_guessed() {
        for (kind, bytes) in [
            (b"long", &[1, 2][..]),
            (b"bool", &[2]),
            (b"utxt", &[1]),
            (b"utf8", &[0xFF]),
            (b"type", b"abcd"),
            (b"obj ", b"abcd"),
        ] {
            assert_eq!(reply(kind, bytes).value(), Value::Other(*kind));
        }
    }

    #[test]
    fn each_mail_keeps_its_own_recipients() {
        let value = list(vec![
            list(vec![address("a@example.com"), address("b@example.com")]),
            list(vec![]),
            reply(b"null", b""),
        ])
        .value();
        assert_eq!(
            address_lists(&value, 3).unwrap(),
            [vec!["a@example.com", "b@example.com"], vec![], vec![]]
        );
    }

    #[test]
    fn a_flat_or_short_list_is_an_error_that_quotes_no_address() {
        let flat = list(vec![address("a@example.com"), address("b@example.com")]).value();
        let error = address_lists(&flat, 2).unwrap_err();
        assert_eq!(
            error,
            "expected 2 entries, got a list of 2 starting with a text"
        );
        let short = list(vec![reply(b"long", &7_i32.to_ne_bytes())]).value();
        assert_eq!(mail_ids(&short, 1).unwrap(), [7]);
        assert!(mail_ids(&short, 2).is_err());
        assert!(dates(&short, 1).is_err());
        let states = list(vec![reply(b"true", b""), reply(b"fals", b"")]).value();
        assert_eq!(yes_or_nos(&states, 2).unwrap(), [true, false]);
        assert!(yes_or_nos(&short, 1).is_err());
    }
}
