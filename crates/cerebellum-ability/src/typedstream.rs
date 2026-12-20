//! Independent reader for the v4, little-endian NSArchiver typedstream grammar.
//!
//! Text is taken only from the NSString field of a supported attributed-string
//! root. Unknown encodings, class versions and malformed graphs are undecodable;
//! searching a blob for printable bytes would mistake attribute data for text.

use crate::{caps, items::TextState};

const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_DEPTH: usize = 32;
const MAX_ENTRIES: usize = 4096;
const MAX_VALUES: usize = 65_536;
const NEW: u8 = 0x84;
const NIL: u8 = 0x85;
const END: u8 = 0x86;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecodedText {
    pub text: Option<String>,
    pub text_state: TextState,
    pub truncated: Vec<String>,
}

pub fn decode_attributed_body(input: &[u8]) -> DecodedText {
    match Reader::text(input) {
        Ok(mut text) => {
            let cut = caps::cut_string(&mut text, caps::FREE_TEXT_BYTES);
            DecodedText {
                text: Some(text),
                text_state: TextState::Ok,
                truncated: if cut { vec!["text".into()] } else { Vec::new() },
            }
        }
        Err(_) => DecodedText {
            text: None,
            text_state: TextState::Undecodable,
            truncated: Vec::new(),
        },
    }
}

/// The step at which `decode_attributed_body` refused an input, or `None`
/// when it decodes. Only a fixed name is reported, never input bytes, so a
/// diagnostic can count why real bodies fail.
pub fn attributed_body_failure(input: &[u8]) -> Option<Undecodable> {
    Reader::text(input).err()
}

/// Why an attributed body is undecodable: one variant per refusal in the
/// reader below.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Undecodable {
    /// The input is over the size limit.
    TooLarge,
    /// The magic bytes or the system version are not the supported v4
    /// little-endian stream, system version 1000.
    Header,
    /// The input ends inside a value.
    Truncated,
    /// The float marker 0x83 where an integer or length was expected.
    IntegerTagFloat,
    /// A new, nil or end marker (0x84 to 0x86) where an integer or length
    /// was expected.
    IntegerTagObject,
    /// A reserved tag (0x80 or 0x88 to 0x91) where an integer or length was
    /// expected.
    IntegerTagReserved,
    /// A reference to a shared string, class, object or C string that does
    /// not exist or is of another kind.
    BadReference,
    /// A byte or string length is negative.
    NegativeLength,
    /// A table size, nesting depth or value count limit was reached.
    Limit,
    /// A type encoding string is empty or longer than 256 bytes.
    BadEncoding,
    /// A `[` array type other than a byte array `[<n>c]` or `[<n>C]` with a
    /// well-formed count.
    ArrayType,
    /// A `{` struct type.
    StructType,
    /// A `(` union type.
    UnionType,
    /// A `^` pointer type.
    PointerType,
    /// Any other unsupported type character.
    OtherType,
    /// Bytes remain after the root value.
    TrailingBytes,
    /// The root value is not one archived object.
    RootNotObject,
    /// The root's class chain is not NSAttributedString (optionally under
    /// NSMutableAttributedString) version 0 over NSObject version 0.
    RootClass,
    /// The root's first field is not an archived object.
    StringNotObject,
    /// The string's class chain is not NSString (optionally under
    /// NSMutableString) version 1 over NSObject version 0.
    StringClass,
    /// The string object does not hold exactly one `+` byte field.
    StringLayout,
    /// The string's bytes are not valid UTF-8.
    InvalidUtf8,
}

impl Undecodable {
    /// Every variant, in declaration order.
    pub const ALL: [Self; 22] = [
        Self::TooLarge,
        Self::Header,
        Self::Truncated,
        Self::IntegerTagFloat,
        Self::IntegerTagObject,
        Self::IntegerTagReserved,
        Self::BadReference,
        Self::NegativeLength,
        Self::Limit,
        Self::BadEncoding,
        Self::ArrayType,
        Self::StructType,
        Self::UnionType,
        Self::PointerType,
        Self::OtherType,
        Self::TrailingBytes,
        Self::RootNotObject,
        Self::RootClass,
        Self::StringNotObject,
        Self::StringClass,
        Self::StringLayout,
        Self::InvalidUtf8,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::TooLarge => "too_large",
            Self::Header => "header",
            Self::Truncated => "truncated",
            Self::IntegerTagFloat => "integer_tag_float",
            Self::IntegerTagObject => "integer_tag_object",
            Self::IntegerTagReserved => "integer_tag_reserved",
            Self::BadReference => "bad_reference",
            Self::NegativeLength => "negative_length",
            Self::Limit => "limit",
            Self::BadEncoding => "bad_encoding",
            Self::ArrayType => "array_type",
            Self::StructType => "struct_type",
            Self::UnionType => "union_type",
            Self::PointerType => "pointer_type",
            Self::OtherType => "other_type",
            Self::TrailingBytes => "trailing_bytes",
            Self::RootNotObject => "root_not_object",
            Self::RootClass => "root_class",
            Self::StringNotObject => "string_not_object",
            Self::StringClass => "string_class",
            Self::StringLayout => "string_layout",
            Self::InvalidUtf8 => "invalid_utf8",
        }
    }
}

use Undecodable::*;
type Result<T> = std::result::Result<T, Undecodable>;

#[derive(Clone, Copy)]
struct Class<'a> {
    name: &'a [u8],
    version: i64,
}

enum Value<'a> {
    Object(Option<usize>),
    Bytes(&'a [u8]),
    Other,
}

struct Group<'a> {
    encoding: &'a [u8],
    values: Vec<Value<'a>>,
}

enum Entry<'a> {
    Pending,
    Class(Vec<Class<'a>>),
    Object {
        classes: Vec<Class<'a>>,
        fields: Vec<Group<'a>>,
    },
    CString,
}

struct Reader<'a> {
    input: &'a [u8],
    offset: usize,
    strings: Vec<&'a [u8]>,
    entries: Vec<Entry<'a>>,
    values: usize,
}

impl<'a> Reader<'a> {
    fn text(input: &'a [u8]) -> Result<String> {
        if input.len() > MAX_BYTES {
            return Err(TooLarge);
        }
        let mut reader = Self {
            input,
            offset: 0,
            strings: Vec::new(),
            entries: Vec::new(),
            values: 0,
        };
        if reader.take(13).ok() != Some(b"\x04\x0bstreamtyped".as_slice())
            || reader.integer().ok() != Some(1000)
        {
            return Err(Header);
        }
        let root = reader.group(0)?;
        if reader.offset != input.len() {
            return Err(TrailingBytes);
        }
        if root.encoding != b"@" {
            return Err(RootNotObject);
        }
        let [Value::Object(Some(root))] = root.values.as_slice() else {
            return Err(RootNotObject);
        };
        let Entry::Object { classes, fields } = &reader.entries[*root] else {
            return Err(RootNotObject);
        };
        let names: Vec<_> = classes.iter().map(|c| (c.name, c.version)).collect();
        if names != [(b"NSAttributedString".as_slice(), 0), (b"NSObject", 0)]
            && names
                != [
                    (b"NSMutableAttributedString".as_slice(), 0),
                    (b"NSAttributedString", 0),
                    (b"NSObject", 0),
                ]
        {
            return Err(RootClass);
        }
        let first = fields.first().ok_or(StringNotObject)?;
        if first.encoding != b"@" {
            return Err(StringNotObject);
        }
        let [Value::Object(Some(string))] = first.values.as_slice() else {
            return Err(StringNotObject);
        };
        let Entry::Object { classes, fields } = &reader.entries[*string] else {
            return Err(StringNotObject);
        };
        let names: Vec<_> = classes.iter().map(|c| (c.name, c.version)).collect();
        if names != [(b"NSString".as_slice(), 1), (b"NSObject", 0)]
            && names
                != [
                    (b"NSMutableString".as_slice(), 1),
                    (b"NSString", 1),
                    (b"NSObject", 0),
                ]
        {
            return Err(StringClass);
        }
        let [field] = fields.as_slice() else {
            return Err(StringLayout);
        };
        if field.encoding != b"+" {
            return Err(StringLayout);
        }
        let [Value::Bytes(bytes)] = field.values.as_slice() else {
            return Err(StringLayout);
        };
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| InvalidUtf8)
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self.offset.checked_add(count).ok_or(Truncated)?;
        let bytes = self.input.get(self.offset..end).ok_or(Truncated)?;
        self.offset = end;
        Ok(bytes)
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn integer(&mut self) -> Result<i64> {
        let first = self.byte()?;
        self.integer_from(first)
    }

    fn integer_from(&mut self, first: u8) -> Result<i64> {
        match first {
            0x81 => Ok(i16::from_le_bytes(self.take(2)?.try_into().map_err(|_| Truncated)?) as i64),
            0x82 => Ok(i32::from_le_bytes(self.take(4)?.try_into().map_err(|_| Truncated)?) as i64),
            0x87 => Ok(i64::from_le_bytes(
                self.take(8)?.try_into().map_err(|_| Truncated)?,
            )),
            0x83 => Err(IntegerTagFloat),
            NEW | NIL | END => Err(IntegerTagObject),
            0x80..=0x91 => Err(IntegerTagReserved),
            _ => Ok(i64::from(first as i8)),
        }
    }

    fn reference(&mut self, first: u8) -> Result<usize> {
        // The reference sequence starts at signed -110 (byte 0x92) and
        // continues through tagged integers once one-byte values run out.
        usize::try_from(
            self.integer_from(first)?
                .checked_add(110)
                .ok_or(BadReference)?,
        )
        .map_err(|_| BadReference)
    }

    fn unshared(&mut self) -> Result<&'a [u8]> {
        let length = usize::try_from(self.integer()?).map_err(|_| NegativeLength)?;
        self.take(length)
    }

    fn shared(&mut self) -> Result<&'a [u8]> {
        match self.byte()? {
            NEW => {
                if self.strings.len() == MAX_ENTRIES {
                    return Err(Limit);
                }
                let text = self.unshared()?;
                self.strings.push(text);
                Ok(text)
            }
            first => {
                let index = self.reference(first)?;
                self.strings.get(index).copied().ok_or(BadReference)
            }
        }
    }

    fn reserve(&mut self) -> Result<usize> {
        if self.entries.len() == MAX_ENTRIES {
            return Err(Limit);
        }
        let index = self.entries.len();
        self.entries.push(Entry::Pending);
        Ok(index)
    }

    fn classes(&mut self) -> Result<Vec<Class<'a>>> {
        let mut new_classes = Vec::new();
        let mut chain = loop {
            match self.byte()? {
                NIL => break Vec::new(),
                NEW => {
                    if new_classes.len() == MAX_DEPTH {
                        return Err(Limit);
                    }
                    let index = self.reserve()?;
                    let name = self.shared()?;
                    let version = self.integer()?;
                    new_classes.push((index, Class { name, version }));
                }
                first => {
                    let index = self.reference(first)?;
                    let Some(Entry::Class(chain)) = self.entries.get(index) else {
                        return Err(BadReference);
                    };
                    break chain.clone();
                }
            }
        };
        for (index, class) in new_classes.into_iter().rev() {
            if chain.len() == MAX_DEPTH {
                return Err(Limit);
            }
            chain.insert(0, class);
            self.entries[index] = Entry::Class(chain.clone());
        }
        Ok(chain)
    }

    fn object(&mut self, depth: usize) -> Result<Value<'a>> {
        if depth > MAX_DEPTH {
            return Err(Limit);
        }
        match self.byte()? {
            NIL => Ok(Value::Object(None)),
            NEW => {
                let index = self.reserve()?;
                let classes = self.classes()?;
                let mut fields = Vec::new();
                while self.input.get(self.offset) != Some(&END) {
                    fields.push(self.group(depth + 1)?);
                }
                self.byte()?;
                self.entries[index] = Entry::Object { classes, fields };
                Ok(Value::Object(Some(index)))
            }
            first => {
                let index = self.reference(first)?;
                if !matches!(
                    self.entries.get(index),
                    Some(Entry::Object { .. } | Entry::Pending)
                ) {
                    return Err(BadReference);
                }
                Ok(Value::Object(Some(index)))
            }
        }
    }

    fn group(&mut self, depth: usize) -> Result<Group<'a>> {
        if depth > MAX_DEPTH {
            return Err(Limit);
        }
        let encoding = self.shared()?;
        if encoding.is_empty() || encoding.len() > 256 {
            return Err(BadEncoding);
        }
        let mut values = Vec::new();
        let mut types = encoding.iter();
        while let Some(ty) = types.next() {
            self.values += 1;
            if self.values > MAX_VALUES {
                return Err(Limit);
            }
            values.push(match ty {
                b'@' => self.object(depth)?,
                b'+' => Value::Bytes(self.unshared()?),
                b'c' | b'C' => {
                    self.byte()?;
                    Value::Other
                }
                b's' | b'S' | b'i' | b'I' | b'l' | b'L' | b'q' | b'Q' | b'B' => {
                    self.integer()?;
                    Value::Other
                }
                b'f' | b'd' => {
                    let first = self.byte()?;
                    if first == 0x83 {
                        self.take(if *ty == b'f' { 4 } else { 8 })?;
                    } else {
                        self.integer_from(first)?;
                    }
                    Value::Other
                }
                b':' | b'%' => {
                    self.shared()?;
                    Value::Other
                }
                b'*' => {
                    match self.byte()? {
                        NIL => (),
                        NEW => {
                            let index = self.reserve()?;
                            self.shared()?;
                            self.entries[index] = Entry::CString;
                        }
                        first => {
                            let index = self.reference(first)?;
                            if !matches!(self.entries.get(index), Some(Entry::CString)) {
                                return Err(BadReference);
                            }
                        }
                    }
                    Value::Other
                }
                // A byte array, which is how an archived NSData stores its
                // bytes (Messages puts one in some text attributes): the
                // type `[<n>c]` followed by exactly n raw bytes. They are
                // attribute data, never text, so they are skipped.
                b'[' => {
                    let count = byte_array_count(&mut types)?;
                    self.take(count)?;
                    Value::Other
                }
                // Other compound layouts need a positively supported encoding
                // before they can be skipped safely; unknown types are not
                // byte scans.
                b'{' => return Err(StructType),
                b'(' => return Err(UnionType),
                b'^' => return Err(PointerType),
                _ => return Err(OtherType),
            });
        }
        Ok(Group { encoding, values })
    }
}

/// The element count of a byte array type, read from the encoding just past
/// its `[`: decimal digits, then `c` or `C`, then `]`. Anything else, or a
/// count too large to be a length, is refused as `ArrayType`.
fn byte_array_count(types: &mut std::slice::Iter<'_, u8>) -> Result<usize> {
    let mut count: usize = 0;
    let mut digits = 0;
    loop {
        match types.next() {
            Some(digit @ b'0'..=b'9') => {
                digits += 1;
                count = count
                    .checked_mul(10)
                    .and_then(|count| count.checked_add(usize::from(digit - b'0')))
                    .filter(|count| *count <= MAX_BYTES)
                    .ok_or(ArrayType)?;
            }
            Some(b'c' | b'C') if digits > 0 => break,
            _ => return Err(ArrayType),
        }
    }
    match types.next() {
        Some(b']') => Ok(count),
        _ => Err(ArrayType),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Built from the v4 grammar: separate shared-string and archived-object
    // tables, an attributed-string root, NSString text and an empty dictionary.
    const IMMUTABLE: &[u8] = b"\x04\x0bstreamtyped\x81\xe8\x03\x84\x01@\x84\x84\x84\x12NSAttributedString\x00\x84\x84\x08NSObject\x00\x85\x92\x84\x84\x84\x08NSString\x01\x94\x84\x01+\x05hello\x86\x84\x02iI\x01\x05\x92\x84\x84\x84\x0cNSDictionary\x00\x94\x84\x01i\x00\x86\x86";

    fn mutable(text: &[u8]) -> Vec<u8> {
        let mut bytes = b"\x04\x0bstreamtyped\x81\xe8\x03\x84\x01@\x84\x84\x84\x19NSMutableAttributedString\x00\x84\x84\x12NSAttributedString\x00\x84\x84\x08NSObject\x00\x85\x92\x84\x84\x84\x0fNSMutableString\x01\x84\x84\x08NSString\x01\x95\x84\x01+".to_vec();
        bytes.push(0x82);
        bytes.extend_from_slice(&(text.len() as i32).to_le_bytes());
        bytes.extend_from_slice(text);
        bytes.extend_from_slice(b"\x86\x86");
        bytes
    }

    #[test]
    fn built_attributed_body_fixtures_return_only_the_nsstring_text() {
        let decoded = decode_attributed_body(IMMUTABLE);
        assert_eq!(decoded.text.as_deref(), Some("hello"));
        assert_eq!(decoded.text_state, TextState::Ok);
        assert!(decoded.truncated.is_empty());
        for text in [
            "",
            "café 日本語 😀",
            "text containing NSString and streamtyped",
        ] {
            let decoded = decode_attributed_body(&mutable(text.as_bytes()));
            assert_eq!(decoded.text.as_deref(), Some(text));
            assert_eq!(decoded.text_state, TextState::Ok);
        }
    }

    #[test]
    fn text_caps_do_not_split_utf8() {
        let prefix = "x".repeat(caps::FREE_TEXT_BYTES - 1);
        let decoded = decode_attributed_body(&mutable(format!("{prefix}😀").as_bytes()));
        assert_eq!(decoded.text.as_deref(), Some(prefix.as_str()));
        assert_eq!(decoded.truncated, vec!["text"]);
    }

    #[test]
    fn unsupported_or_invalid_bodies_are_undecodable_never_guessed() {
        let mut wrong_class = IMMUTABLE.to_vec();
        let name = wrong_class
            .windows(18)
            .position(|w| w == b"NSAttributedString")
            .unwrap();
        wrong_class[name] = b'X';
        let mut wrong_version = IMMUTABLE.to_vec();
        wrong_version[name + 18] = 2;
        let mut bad_reference = IMMUTABLE.to_vec();
        let superclass = bad_reference.iter().position(|b| *b == 0x94).unwrap();
        bad_reference[superclass] = 0xff;
        let mut trailing = IMMUTABLE.to_vec();
        trailing.extend_from_slice(b"guess this text");
        for input in [
            b"printable but not archived".as_slice(),
            mutable(b"\xff").as_slice(),
            &wrong_class,
            &wrong_version,
            &bad_reference,
            &trailing,
        ] {
            let decoded = decode_attributed_body(input);
            assert_eq!(decoded.text, None);
            assert_eq!(decoded.text_state, TextState::Undecodable);
            assert!(decoded.truncated.is_empty());
        }
    }

    /// `IMMUTABLE` with the first occurrence of `from` replaced by `to`.
    fn replaced(from: &[u8], to: &[u8]) -> Vec<u8> {
        let at = IMMUTABLE
            .windows(from.len())
            .position(|w| w == from)
            .unwrap();
        [&IMMUTABLE[..at], to, &IMMUTABLE[at + from.len()..]].concat()
    }

    /// `IMMUTABLE` whose dictionary count field has the type encoding `encoding`.
    fn dictionary_encoding(encoding: &[u8]) -> Vec<u8> {
        let mut to = vec![0x84, encoding.len() as u8];
        to.extend_from_slice(encoding);
        to.extend_from_slice(b"\x00\x86\x86");
        replaced(b"\x84\x01i\x00\x86\x86", &to)
    }

    #[test]
    fn each_refusal_names_the_step_that_refused_it() {
        const HEADER: &[u8] = b"\x04\x0bstreamtyped\x81\xe8\x03";
        let header = |rest: &[u8]| [HEADER, rest].concat();
        // Objects nested one level deeper per repetition, each of class `A`.
        let mut deep = header(b"\x84\x01@\x84\x84\x84\x01A\x00\x85");
        for _ in 0..MAX_DEPTH + 2 {
            deep.extend_from_slice(b"\x92\x84\x93");
        }
        let cases: [(Vec<u8>, Undecodable); 23] = [
            (vec![0; MAX_BYTES + 1], TooLarge),
            (b"printable but not archived".to_vec(), Header),
            (replaced(b"\x81\xe8\x03", b"\x81\xe7\x03"), Header),
            (IMMUTABLE[..IMMUTABLE.len() - 1].to_vec(), Truncated),
            (replaced(b"\x05hello", b"\x83hello"), IntegerTagFloat),
            (replaced(b"\x05hello", b"\x85hello"), IntegerTagObject),
            (replaced(b"\x05hello", b"\x80hello"), IntegerTagReserved),
            (replaced(b"\x94", b"\xff"), BadReference),
            (replaced(b"\x05hello", b"\xffhello"), NegativeLength),
            (deep, Limit),
            (header(b"\x84\x00"), BadEncoding),
            // An array of anything but bytes is still refused.
            (dictionary_encoding(b"[4i]"), ArrayType),
            (dictionary_encoding(b"{CGPoint=dd}"), StructType),
            (dictionary_encoding(b"(u=ic)"), UnionType),
            (dictionary_encoding(b"^i"), PointerType),
            (dictionary_encoding(b"?"), OtherType),
            ([IMMUTABLE, b"guess this text"].concat(), TrailingBytes),
            (header(b"\x84\x01i\x05"), RootNotObject),
            (
                replaced(b"NSAttributedString\x00", b"NSAttributedString\x02"),
                RootClass,
            ),
            (
                replaced(
                    b"\x92\x84\x84\x84\x08NSString\x01\x94\x84\x01+\x05hello\x86",
                    b"\x92\x85",
                ),
                StringNotObject,
            ),
            (replaced(b"NSString\x01", b"NSString\x02"), StringClass),
            // A second `+` field, naming the shared string `+` (index 4).
            (replaced(b"hello\x86", b"hello\x96\x00\x86"), StringLayout),
            (mutable(b"\xff"), InvalidUtf8),
        ];
        let mut named = Vec::new();
        for (input, expected) in cases {
            assert_eq!(
                attributed_body_failure(&input),
                Some(expected),
                "{expected:?}"
            );
            assert_eq!(
                decode_attributed_body(&input).text_state,
                TextState::Undecodable
            );
            named.push(expected);
        }
        named.dedup();
        assert_eq!(named, Undecodable::ALL);
        assert_eq!(attributed_body_failure(IMMUTABLE), None);
        assert_eq!(attributed_body_failure(&mutable(b"")), None);
        let names: std::collections::BTreeSet<_> =
            Undecodable::ALL.iter().map(|exit| exit.name()).collect();
        assert_eq!(names.len(), Undecodable::ALL.len());
    }

    /// `IMMUTABLE` whose attribute dictionary holds one entry, shaped like the
    /// data-detector attribute Messages writes: an NSString key and an NSData
    /// value, archived as an `i` length and then `array_type` followed by
    /// `data` as raw bytes.
    fn with_data_attribute(array_type: &[u8], data: &[u8]) -> Vec<u8> {
        // The entry count, as a new shared string `i` (string 7).
        let mut entry = b"\x84\x01i\x01".to_vec();
        // The key: an NSString (class entry 4) with a `+` field (string 4).
        entry.extend_from_slice(b"\x92\x84\x96\x96\x1e__kIMDataDetectedAttributeName\x86");
        // The value: a new NSData class over NSObject (class entry 2), then
        // its length as an `i` field (string 7).
        entry.extend_from_slice(b"\x92\x84\x84\x84\x06NSData\x00\x94\x99");
        entry.push(data.len() as u8);
        entry.extend_from_slice(&[0x84, array_type.len() as u8]);
        entry.extend_from_slice(array_type);
        entry.extend_from_slice(data);
        // The ends of the NSData, the dictionary and the root.
        entry.extend_from_slice(b"\x86\x86\x86");
        replaced(b"\x84\x01i\x00\x86\x86", &entry)
    }

    /// Bytes that would be misread as markers or text if they were parsed
    /// rather than skipped by their count.
    const DATA: &[u8] = b"\x86\x84\x92+\x05hello\x85\x00\xff";

    #[test]
    fn a_byte_array_attribute_is_skipped_by_its_count() {
        for (array_type, data) in [
            (b"[13c]".as_slice(), DATA),
            (b"[13C]", DATA),
            (b"[0c]", b"".as_slice()),
            (b"[013c]", DATA),
        ] {
            let input = with_data_attribute(array_type, data);
            assert_eq!(attributed_body_failure(&input), None);
            let decoded = decode_attributed_body(&input);
            assert_eq!(decoded.text.as_deref(), Some("hello"));
            assert_eq!(decoded.text_state, TextState::Ok);
        }
    }

    #[test]
    fn a_malformed_byte_array_is_refused() {
        for (array_type, expected) in [
            (b"[c]".as_slice(), ArrayType),
            (b"[12]", ArrayType),
            (b"[12x]", ArrayType),
            (b"[12c", ArrayType),
            (b"[12cc]", ArrayType),
            (b"[-1c]", ArrayType),
            (b"[1[12c]]", ArrayType),
            (b"[99999999999999999999999c]", ArrayType),
            (b"[16777217c]", ArrayType),
            // A count past the end of the input.
            (b"[200c]", Truncated),
        ] {
            let input = with_data_attribute(array_type, DATA);
            assert_eq!(
                attributed_body_failure(&input),
                Some(expected),
                "{}",
                String::from_utf8_lossy(array_type)
            );
            assert_eq!(decode_attributed_body(&input).text, None);
        }
        // A count short of the data leaves bytes the grammar cannot read.
        let short = with_data_attribute(b"[12c]", DATA);
        assert_ne!(attributed_body_failure(&short), None);
        assert_eq!(decode_attributed_body(&short).text, None);
        let fixture = with_data_attribute(b"[13c]", DATA);
        for end in 0..fixture.len() {
            let decoded = decode_attributed_body(&fixture[..end]);
            assert_eq!(decoded.text_state, TextState::Undecodable, "prefix {end}");
            assert_eq!(decoded.text, None);
        }
    }

    #[test]
    fn truncated_and_garbled_typedstream_never_panics() {
        for end in 0..IMMUTABLE.len() {
            let decoded = decode_attributed_body(&IMMUTABLE[..end]);
            assert_eq!(decoded.text_state, TextState::Undecodable, "prefix {end}");
            assert_eq!(decoded.text, None);
        }
        for index in 0..IMMUTABLE.len() {
            for byte in [0, 0x81, 0x82, 0x84, 0x85, 0x86, 0x87, 0xff] {
                let mut garbled = IMMUTABLE.to_vec();
                garbled[index] = byte;
                let decoded = decode_attributed_body(&garbled);
                if decoded.text_state != TextState::Ok {
                    assert_eq!(decoded.text, None);
                }
            }
        }
        let oversized = vec![0; MAX_BYTES + 1];
        assert_eq!(
            decode_attributed_body(&oversized).text_state,
            TextState::Undecodable
        );
    }
}
