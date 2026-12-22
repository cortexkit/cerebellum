use std::{collections::HashSet, fmt::Write, ops::Range};

use super::{invalid, push_member, PackageError, PackageReason, PackageReason::*};

#[derive(Clone, Copy)]
pub(crate) enum Mode {
    AbilityManifest,
    UniqueMembers,
    UniqueTopLevel,
    Inspect,
}

impl Mode {
    fn checks_duplicates(self, depth: usize) -> bool {
        match self {
            Self::AbilityManifest | Self::UniqueMembers => true,
            Self::UniqueTopLevel => depth == 1,
            Self::Inspect => false,
        }
    }
}

/// Inspect decoded member names and, for ability manifests, original number spellings.
pub(crate) fn check(bytes: &[u8], mode: Mode) -> Result<(), PackageError> {
    check_with_path(bytes, mode).map_err(|(reason, path)| {
        let mut field = String::new();
        for segment in path {
            match segment {
                Segment::Key(key) => push_member(&mut field, &key),
                Segment::Index(index) => write!(field, "/{index}").expect("writing to String"),
            }
        }
        invalid(field, reason)
    })
}

pub(crate) fn check_with_path(
    bytes: &[u8],
    mode: Mode,
) -> Result<(), (PackageReason, Vec<Segment>)> {
    let mut scanner = Scanner::new(bytes, mode);
    scanner.scan(None).map_err(|reason| {
        // Syntax errors have always pointed at the document root.
        let path = if reason == ManifestNotJson {
            Vec::new()
        } else {
            scanner.path
        };
        (reason, path)
    })
}

pub(crate) fn inspect(
    bytes: &[u8],
    mut member: impl FnMut(&[Segment], Range<usize>),
) -> Result<(), PackageReason> {
    Scanner::new(bytes, Mode::Inspect).scan(Some(&mut member))
}

type Visitor<'a> = dyn FnMut(&[Segment], Range<usize>) + 'a;

struct Scanner<'a> {
    bytes: &'a [u8],
    mode: Mode,
    pos: usize,
    path: Vec<Segment>,
    frames: Vec<Frame>,
}

pub(crate) enum Segment {
    Key(String),
    Index(usize),
}

enum Frame {
    Object(HashSet<String>),
    Array(usize),
}

#[derive(Clone, Copy)]
enum Next {
    Value,
    FirstMember,
    Member,
    FirstElement,
    Element,
    AfterValue,
}

impl<'a> Scanner<'a> {
    fn new(bytes: &'a [u8], mode: Mode) -> Self {
        Self {
            bytes,
            mode,
            pos: 0,
            path: Vec::new(),
            frames: Vec::new(),
        }
    }

    fn scan(&mut self, mut visit: Option<&mut Visitor<'_>>) -> Result<(), PackageReason> {
        use Next::*;

        // Keep container state off the call stack. Retain the path as segments
        // so successful scans do not repeatedly copy enclosing member names.
        let mut next = Value;
        let mut starts = Vec::new();
        loop {
            // Don't scan deeper than serde_json can parse in catalog manifests,
            // which can be much larger than an ability manifest.
            if !matches!(self.mode, Mode::AbilityManifest) && self.frames.len() >= 128 {
                return Err(ManifestNotJson);
            }
            // Observe the token before skipping trailing separator whitespace.
            if matches!(next, AfterValue) {
                if let Some(visit) = visit.as_deref_mut() {
                    let start = starts.pop().expect("visited value has a start");
                    visit(&self.path, start..self.pos);
                }
            }
            self.skip_while(|byte| matches!(byte, b' ' | b'\n' | b'\r' | b'\t'));
            next = match next {
                Value => {
                    if visit.is_some() {
                        starts.push(self.pos);
                    }
                    self.value()?
                }
                FirstMember if self.consume(b'}') => {
                    self.frames.pop();
                    AfterValue
                }
                FirstElement if self.consume(b']') => {
                    self.frames.pop();
                    AfterValue
                }
                FirstMember | Member => {
                    let name = self.string()?;
                    let check_duplicate = self.mode.checks_duplicates(self.frames.len());
                    let Some(Frame::Object(seen)) = self.frames.last_mut() else {
                        unreachable!()
                    };
                    let fresh = !check_duplicate || seen.insert(name.clone());
                    self.path.push(Segment::Key(name));
                    self.skip_while(|byte| matches!(byte, b' ' | b'\n' | b'\r' | b'\t'));
                    self.require(b':')?;
                    if !fresh {
                        return Err(DuplicateMember);
                    }
                    Value
                }
                FirstElement | Element => {
                    let Some(Frame::Array(index)) = self.frames.last_mut() else {
                        unreachable!()
                    };
                    self.path.push(Segment::Index(*index));
                    *index += 1;
                    Value
                }
                AfterValue => {
                    let (close, sibling) = match self.frames.last() {
                        Some(Frame::Object(_)) => (b'}', Member),
                        Some(Frame::Array(_)) => (b']', Element),
                        None if self.peek().is_none() => return Ok(()),
                        None => return Err(ManifestNotJson),
                    };
                    self.path.pop();
                    if self.consume(b',') {
                        sibling
                    } else {
                        self.require(close)?;
                        self.frames.pop();
                        AfterValue
                    }
                }
            };
        }
    }

    fn value(&mut self) -> Result<Next, PackageReason> {
        match self.peek() {
            Some(b'{') => {
                self.pos += 1;
                self.frames.push(Frame::Object(HashSet::new()));
                return Ok(Next::FirstMember);
            }
            Some(b'[') => {
                self.pos += 1;
                self.frames.push(Frame::Array(0));
                return Ok(Next::FirstElement);
            }
            Some(b'"') => {
                self.string()?;
            }
            Some(b'-' | b'0'..=b'9') => self.number()?,
            Some(b't') => self.literal(b"true")?,
            Some(b'f') => self.literal(b"false")?,
            Some(b'n') => self.literal(b"null")?,
            _ => return Err(ManifestNotJson),
        }
        Ok(Next::AfterValue)
    }

    fn string(&mut self) -> Result<String, PackageReason> {
        let start = self.pos;
        self.require(b'"')?;
        while let Some(byte) = self.peek() {
            self.pos += 1;
            if byte == b'"' {
                // Decode exactly a string token, including Unicode escapes, not a map.
                return serde_json::from_slice(&self.bytes[start..self.pos])
                    .map_err(|_| ManifestNotJson);
            }
            if byte == b'\\' {
                self.peek().ok_or(ManifestNotJson)?;
                self.pos += 1;
            }
        }
        Err(ManifestNotJson)
    }

    fn number(&mut self) -> Result<(), PackageReason> {
        let negative = self.consume(b'-');
        let start = self.pos;
        if self.consume(b'0') {
            if matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(ManifestNotJson);
            }
        } else {
            self.digits()?;
        }
        let magnitude = &self.bytes[start..self.pos];
        let fraction = self.consume(b'.');
        if fraction {
            self.digits()?;
        }
        let exponent = self.consume(b'e') || self.consume(b'E');
        if exponent {
            if !self.consume(b'+') {
                self.consume(b'-');
            }
            self.digits()?;
        }
        if !matches!(self.mode, Mode::AbilityManifest) {
            return Ok(());
        }
        if fraction || exponent || (negative && magnitude == b"0") {
            return Err(NumberNotInteger);
        }
        const MAX: &[u8] = b"9007199254740991";
        if magnitude.len() > MAX.len() || (magnitude.len() == MAX.len() && magnitude > MAX) {
            return Err(NumberOutOfRange);
        }
        Ok(())
    }

    fn digits(&mut self) -> Result<(), PackageReason> {
        let start = self.pos;
        self.skip_while(|byte| byte.is_ascii_digit());
        if self.pos == start {
            Err(ManifestNotJson)
        } else {
            Ok(())
        }
    }

    fn literal(&mut self, literal: &[u8]) -> Result<(), PackageReason> {
        if self.bytes[self.pos..].starts_with(literal) {
            self.pos += literal.len();
            Ok(())
        } else {
            Err(ManifestNotJson)
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn consume(&mut self, byte: u8) -> bool {
        if self.peek() == Some(byte) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn require(&mut self, byte: u8) -> Result<(), PackageReason> {
        if self.consume(byte) {
            Ok(())
        } else {
            Err(ManifestNotJson)
        }
    }

    fn skip_while(&mut self, accept: impl Fn(u8) -> bool) {
        while self.peek().is_some_and(&accept) {
            self.pos += 1;
        }
    }
}
