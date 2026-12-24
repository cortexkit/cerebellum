//! Takes the header fields that reading an email needs out of a header block,
//! before the header parser sees any of it.
//!
//! Strangers write these headers, and for some of them the parser's time grows
//! with the square or the cube of their length: a single email could keep it
//! busy for days. So every other field is passed over unread, and a needed one
//! that is far larger than in real mail makes the email unreadable.

use std::time::Instant;

use mailparse::MailHeader;

use super::ParseError;

/// All fields that an email, or one of its parts, begins with. The mail server Exim
/// accepts no more either. An address of two bytes takes about 64 bytes of memory
/// once it is read, so without this limit one email could take gigabytes.
pub(super) const MAX_BLOCK_BYTES: usize = 1024 * 1024;
/// One line as it stands in the email. RFC 5322 allows 998 bytes, but some
/// programs write all recipients into one line: this has room for about 600.
const MAX_LINE_BYTES: usize = 32 * 1024;
/// One field with all its folded lines. The mail server Postfix cuts longer
/// ones at 100 KiB. This has room for about 2,000 recipients with their names.
const MAX_FIELD_BYTES: usize = 128 * 1024;
/// Encoded words (`=?utf-8?Q?Ada?=`) in one field. A long name takes two or
/// three, so this is enough for several hundred recipients.
const MAX_ENCODED_WORDS: usize = 2_000;
/// Parameters of one `Content-Type` or `Content-Disposition`. A file name of
/// 255 characters that each take nine bytes when encoded is written in about 40
/// pieces, each a parameter of its own.
const MAX_PARAMETERS: usize = 100;
/// The parser's steps for all encoded words of one email. For each word it looks
/// at every `?=` up to the word's end, and each time counts the characters from
/// the start of the line. A usual line takes a few hundred steps, and 2,000 words
/// in lines of the longest size about 200 million. This many take well under a
/// second.
const MAX_DECODING_STEPS: usize = 500_000_000;

/// The name of a field that is read, and whether it counts each time it is
/// repeated. Otherwise the first one counts.
type Field = (&'static str, bool);

const NEEDED: [Field; 7] = [
    ("Content-Type", false),
    ("Content-Disposition", false),
    ("Content-Transfer-Encoding", false),
    // These only on the outermost level.
    ("Subject", false),
    ("From", true),
    ("To", true),
    ("Cc", true),
];
const NEEDED_OF_A_PART: usize = 3;

/// Of a whole email.
pub(super) const ALL: &[Field] = NEEDED.as_slice();
/// Of one part of an email.
pub(super) const OF_A_PART: &[Field] = NEEDED.split_at(NEEDED_OF_A_PART).0;
pub(super) const CONTENT_TYPE: &[Field] = NEEDED.split_at(1).0;

/// What reading one email may still take.
pub(super) struct Budget {
    until: Option<Instant>,
    decoding_steps: usize,
}

impl Budget {
    pub(super) fn new(until: Option<Instant>) -> Self {
        Self {
            until,
            decoding_steps: MAX_DECODING_STEPS,
        }
    }

    pub(super) fn check_time(&self) -> Result<(), ParseError> {
        match self.until {
            Some(until) if Instant::now() >= until => Err(ParseError::Malformed),
            _ => Ok(()),
        }
    }

    /// Whether the parser can read this field in a short time.
    fn admit(&mut self, field: &[u8]) -> Result<(), ParseError> {
        self.check_time()?;
        if field.len() > MAX_FIELD_BYTES {
            return Err(ParseError::Malformed);
        }
        let mut words = 0;
        for line in field.split(|byte| *byte == b'\n') {
            if line.len() > MAX_LINE_BYTES {
                return Err(ParseError::Malformed);
            }
            let line = encoded_words(line);
            words += line.words;
            self.decoding_steps = self
                .decoding_steps
                .checked_sub(line.steps)
                .ok_or(ParseError::Malformed)?;
        }
        if words > MAX_ENCODED_WORDS {
            return Err(ParseError::Malformed);
        }
        Ok(())
    }
}

/// The `needed` fields of the header block that `raw` begins with, in their order,
/// and where the body begins.
pub(super) fn read<'a>(
    raw: &'a [u8],
    needed: &[Field],
    budget: &mut Budget,
) -> Result<(Vec<MailHeader<'a>>, usize), ParseError> {
    let mut seen = [false; NEEDED.len()];
    let mut fields = Vec::new();
    let mut at = 0;
    loop {
        match &raw[at..] {
            [] => break,
            [b'\n', ..] => {
                at += 1;
                break;
            }
            [b'\r', b'\n', ..] => {
                at += 2;
                break;
            }
            // Neither a field nor the end of the block.
            [b'\r' | b' ', ..] => return Err(ParseError::Malformed),
            _ => {}
        }
        let field = &raw[at..at + length(&raw[at..])];
        at += field.len();
        if at > MAX_BLOCK_BYTES {
            return Err(ParseError::Malformed);
        }
        let name = field.split(|byte| matches!(byte, b':' | b'\n')).next();
        let Some(place) = needed.iter().position(|(needed, _)| {
            name.is_some_and(|name| name.eq_ignore_ascii_case(needed.as_bytes()))
        }) else {
            continue;
        };
        if std::mem::replace(&mut seen[place], true) && !needed[place].1 {
            continue;
        }
        budget.admit(field)?;
        if place < NEEDED_OF_A_PART {
            check_parameters(field)?;
        }
        let (header, _) = mailparse::parse_header(field).map_err(|_| ParseError::Malformed)?;
        fields.push(header);
    }
    Ok((fields, at))
}

/// A value has to be checked once more after it is decoded, because an encoded
/// word can hold parameters too.
pub(super) fn check_parameters(field: &[u8]) -> Result<(), ParseError> {
    let parameters = field.iter().filter(|byte| **byte == b';').count();
    if parameters > MAX_PARAMETERS {
        return Err(ParseError::Malformed);
    }
    Ok(())
}

/// The length of the field that `raw` begins with, folded lines and the last line
/// break included.
fn length(raw: &[u8]) -> usize {
    let line_end = |start: usize| {
        let end = raw[start..].iter().position(|byte| *byte == b'\n');
        end.map_or(raw.len(), |end| start + end + 1)
    };
    let mut end = line_end(0);
    // The parser takes a line without a colon for a whole field.
    if raw[..end].contains(&b':') {
        while matches!(raw.get(end), Some(b' ' | b'\t')) {
            end = line_end(end);
        }
    }
    end
}

pub(super) struct EncodedWords {
    words: usize,
    pub(super) steps: usize,
}

/// Counts the encoded words of one line, and the parser's steps for them.
pub(super) fn encoded_words(line: &[u8]) -> EncodedWords {
    // The parser finds the character behind a `?=` by its place in bytes. In a
    // line with longer characters that is another one, so no `?=` can be relied
    // on to end a word.
    let ascii = line.is_ascii();
    let ends_word = |next: Option<&u8>| {
        ascii
            && next.is_none_or(|next| {
                char::from(*next).is_whitespace()
                    || matches!(next, b'"' | b'(' | b')' | b'<' | b'>' | b',')
            })
    };
    let mut words = 0;
    let mut looks = 0;
    // How often the parser looks for the end of a word when it begins to look
    // one byte behind here, and two bytes behind here.
    let (mut one_behind, mut two_behind) = (0, 0);
    for at in (0..line.len().saturating_sub(1)).rev() {
        let from_here = match &line[at..at + 2] {
            b"?=" if ends_word(line.get(at + 2)) => 1,
            b"?=" => one_behind + 1,
            b"=?" => {
                words += 1;
                // The parser looks for the end behind these two bytes. In `=?=`
                // the `?=` shares one with them, so it ends another word but
                // never this one. One more for the character in front of the word.
                looks += two_behind + 1;
                one_behind
            }
            _ => one_behind,
        };
        two_behind = one_behind;
        one_behind = from_here;
    }
    EncodedWords {
        words,
        steps: looks * line.len(),
    }
}
