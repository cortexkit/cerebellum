//! Plain text from an HTML mail body, for a message that has no text/plain
//! part, close to what Mail's own message preview shows.
//!
//! The conversion only reads the string it is given: nothing is fetched, and
//! images, links, styles and scripts are dropped. It is a single forward scan
//! that never builds an element tree, so deeply nested or unclosed markup
//! costs no extra memory or stack. The scan stops once the text is longer
//! than the body cap; the caller's cap then cuts it and flags `body` as
//! truncated.

use crate::caps;

/// Elements whose content is never text: their content is skipped up to the
/// matching end tag.
const SKIPPED: &[&str] = &["script", "style", "title", "template", "noscript"];

/// Elements whose start and end end the current line.
const BLOCKS: &[&str] = &[
    "address",
    "article",
    "aside",
    "center",
    "dd",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "header",
    "hr",
    "li",
    "main",
    "nav",
    "ol",
    "pre",
    "section",
    "tbody",
    "tfoot",
    "thead",
    "tr",
    "ul",
];

/// Elements whose start and end also leave a blank line, as a paragraph.
const PARAGRAPHS: &[&str] = &[
    "blockquote",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "p",
    "table",
];

/// Table cells: a space keeps neighbouring cells' words apart.
const CELLS: &[&str] = &["td", "th"];

/// Elements that make no line or space of their own but, like the ones above,
/// can only stand in the body.
const INLINE: &[&str] = &[
    "a", "abbr", "b", "bdi", "bdo", "big", "button", "cite", "code", "del", "em", "font", "i",
    "iframe", "img", "input", "ins", "kbd", "label", "mark", "map", "picture", "q", "s", "samp",
    "select", "small", "span", "strike", "strong", "sub", "sup", "svg", "textarea", "time", "tt",
    "u", "var", "video",
];

/// Whether a start tag ends a `head` that was never closed. Elements that a
/// `head` may hold, and unknown ones such as Outlook's `xml`, don't.
fn starts_body(name: &str) -> bool {
    matches!(name, "body" | "br")
        || [BLOCKS, PARAGRAPHS, CELLS, INLINE]
            .iter()
            .any(|names| names.contains(&name))
}

/// Converts `html` to plain text: tags are removed; `head`, scripts, styles
/// and comments are dropped; character references are decoded; `br` and
/// block elements become line breaks; runs of whitespace collapse to one
/// space, and blank lines to at most one.
pub(crate) fn to_text(html: &str) -> String {
    let mut out = Text::default();
    let bytes = html.as_bytes();
    let mut at = 0;
    // Inside `head`, text is never shown, though tags are still read so its
    // scripts and styles are skipped whole.
    let mut in_head = false;
    while at < bytes.len() && out.text.len() <= caps::BODY_BYTES {
        match bytes[at] {
            b'<' => {
                let rest = &bytes[at + 1..];
                if rest.starts_with(b"!--") {
                    at = find(bytes, at + 4, b"-->").map_or(bytes.len(), |end| end + 3);
                } else if rest.first().is_some_and(|b| matches!(b, b'!' | b'?')) {
                    // A doctype, processing instruction or CDATA section.
                    at = find(bytes, at, b">").map_or(bytes.len(), |end| end + 1);
                } else if let Some(tag) = Tag::read(bytes, at) {
                    at = tag.end;
                    let name = tag.name.as_str();
                    if in_head && !tag.closing && starts_body(name) {
                        // Both `</head>` and `<body>` may be left out.
                        in_head = false;
                    }
                    if !tag.closing && SKIPPED.contains(&name) {
                        at = skip_raw_text(bytes, at, name);
                    } else if name == "head" {
                        in_head = !tag.closing;
                    } else if !in_head {
                        if name == "br" {
                            out.line_break(1, true);
                        } else if PARAGRAPHS.contains(&name) {
                            out.line_break(2, false);
                        } else if BLOCKS.contains(&name) {
                            out.line_break(1, false);
                        } else if CELLS.contains(&name) {
                            out.space = true;
                        }
                    }
                } else {
                    // A `<` that does not start markup is text.
                    if !in_head {
                        out.push('<');
                    }
                    at += 1;
                }
            }
            b'&' => {
                let (decoded, used) = reference(&html[at..]);
                if !in_head {
                    match decoded {
                        Some(c) => out.push(c),
                        None => out.push('&'),
                    }
                }
                at += used;
            }
            _ => {
                let c = html[at..].chars().next().unwrap_or('\u{FFFD}');
                if !in_head {
                    out.push(c);
                }
                at += c.len_utf8();
            }
        }
    }
    out.text
}

/// The text built so far, with whitespace and line breaks held back until
/// the next visible character, so none trail at the end of a line or text.
#[derive(Default)]
struct Text {
    text: String,
    space: bool,
    breaks: usize,
}

impl Text {
    fn push(&mut self, c: char) {
        match c {
            // Spaces, including the no-break space that mail uses for layout.
            ' ' | '\t' | '\n' | '\r' | '\x0c' | '\u{a0}' => {
                self.space = true;
            }
            // Invisible characters, often used to pad a hidden preview line.
            '\u{ad}' | '\u{34f}' | '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}' => {}
            c => {
                if !self.text.is_empty() {
                    if self.breaks > 0 {
                        for _ in 0..self.breaks {
                            self.text.push('\n');
                        }
                    } else if self.space {
                        self.text.push(' ');
                    }
                }
                self.breaks = 0;
                self.space = false;
                self.text.push(c);
            }
        }
    }

    /// Ends the line with `count` line breaks in all. `br` adds a break on
    /// top of those already held (`add`); a block only makes sure the line
    /// has ended, so nested blocks do not stack blank lines.
    fn line_break(&mut self, count: usize, add: bool) {
        self.breaks = if add {
            (self.breaks + count).min(2)
        } else {
            self.breaks.max(count)
        };
        self.space = false;
    }
}

/// A start or end tag: its lowercase name and the offset just past its `>`.
struct Tag {
    name: String,
    closing: bool,
    end: usize,
}

impl Tag {
    /// Reads the tag starting at the `<` at `start`, or `None` when no tag
    /// name follows it. A tag left open at the end of the input runs to the
    /// end, so its attributes are never shown as text.
    fn read(bytes: &[u8], start: usize) -> Option<Self> {
        let mut at = start + 1;
        let closing = bytes.get(at) == Some(&b'/');
        if closing {
            at += 1;
        }
        if !bytes.get(at)?.is_ascii_alphabetic() {
            return None;
        }
        let name_start = at;
        while bytes
            .get(at)
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b':')
        {
            at += 1;
        }
        let name = String::from_utf8_lossy(&bytes[name_start..at]).to_ascii_lowercase();
        // Attribute values may hold `>` inside quotes.
        let mut quote = None;
        while let Some(&b) = bytes.get(at) {
            at += 1;
            match (quote, b) {
                (None, b'"' | b'\'') => quote = Some(b),
                (Some(open), b) if b == open => quote = None,
                (None, b'>') => break,
                _ => {}
            }
        }
        Some(Self {
            name,
            closing,
            end: at,
        })
    }
}

/// The offset just past the end tag `</name>` at or after `from`, or the end
/// of the input when the element is never closed.
fn skip_raw_text(bytes: &[u8], from: usize, name: &str) -> usize {
    let mut at = from;
    while let Some(open) = find(bytes, at, b"</") {
        let after = open + 2 + name.len();
        let matches = bytes
            .get(open + 2..after)
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(name.as_bytes()))
            && !bytes.get(after).is_some_and(u8::is_ascii_alphanumeric);
        if matches {
            return find(bytes, after, b">").map_or(bytes.len(), |end| end + 1);
        }
        at = open + 2;
    }
    bytes.len()
}

fn find(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    bytes
        .get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| from + offset)
}

/// Decodes the character reference at the start of `text`, which begins with
/// `&`. Returns the character, or `None` when it is not a reference this
/// reader knows, and how many bytes were read; an unknown reference is shown
/// as written, as a browser does.
fn reference(text: &str) -> (Option<char>, usize) {
    let body = &text[1..];
    if let Some(number) = body.strip_prefix('#') {
        let (digits, radix) = match number.strip_prefix(['x', 'X']) {
            Some(hex) => (hex, 16),
            None => (number, 10),
        };
        let length = digits
            .bytes()
            .take_while(|b| (*b as char).is_digit(radix))
            .count();
        if length == 0 {
            return (None, 1);
        }
        let prefix = text.len() - digits.len();
        let mut used = prefix + length;
        if digits[length..].starts_with(';') {
            used += 1;
        }
        // Too many digits for any character is the replacement character.
        let value = u32::from_str_radix(&digits[..length.min(8)], radix)
            .ok()
            .filter(|_| length <= 8);
        return (Some(numeric(value)), used);
    }
    let length = body
        .bytes()
        .take_while(u8::is_ascii_alphanumeric)
        .take(32)
        .count();
    if !body[length..].starts_with(';') {
        // Without a `;` only the oldest, most common names are references.
        return match &body[..length] {
            "amp" => (Some('&'), 4),
            "lt" => (Some('<'), 3),
            "gt" => (Some('>'), 3),
            "quot" => (Some('"'), 5),
            "nbsp" => (Some('\u{a0}'), 5),
            _ => (None, 1),
        };
    }
    match named(&body[..length]) {
        Some(c) => (Some(c), length + 2),
        None => (None, 1),
    }
}

/// The character a numeric reference names. As in HTML, 0x80 to 0x9F are
/// read as windows-1252, and zero, surrogates and values past Unicode are the
/// replacement character.
fn numeric(value: Option<u32>) -> char {
    const WINDOWS_1252: [char; 32] = [
        '\u{20ac}', '\u{81}', '\u{201a}', '\u{192}', '\u{201e}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{2c6}', '\u{2030}', '\u{160}', '\u{2039}', '\u{152}', '\u{8d}', '\u{17d}',
        '\u{8f}', '\u{90}', '\u{2018}', '\u{2019}', '\u{201c}', '\u{201d}', '\u{2022}', '\u{2013}',
        '\u{2014}', '\u{2dc}', '\u{2122}', '\u{161}', '\u{203a}', '\u{153}', '\u{9d}', '\u{17e}',
        '\u{178}',
    ];
    match value {
        Some(value @ 0x80..=0x9f) => WINDOWS_1252[(value - 0x80) as usize],
        Some(0) | None => '\u{fffd}',
        Some(value) => char::from_u32(value).unwrap_or('\u{fffd}'),
    }
}

/// The named references mail most often uses. Others stay as written.
fn named(name: &str) -> Option<char> {
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        "ensp" => '\u{2002}',
        "emsp" => '\u{2003}',
        "thinsp" => '\u{2009}',
        "zwnj" => '\u{200c}',
        "zwj" => '\u{200d}',
        "lrm" => '\u{200e}',
        "rlm" => '\u{200f}',
        "shy" => '\u{ad}',
        "ndash" => '\u{2013}',
        "mdash" => '\u{2014}',
        "lsquo" => '\u{2018}',
        "rsquo" => '\u{2019}',
        "sbquo" => '\u{201a}',
        "ldquo" => '\u{201c}',
        "rdquo" => '\u{201d}',
        "bdquo" => '\u{201e}',
        "laquo" => '\u{ab}',
        "raquo" => '\u{bb}',
        "lsaquo" => '\u{2039}',
        "rsaquo" => '\u{203a}',
        "hellip" => '\u{2026}',
        "bull" => '\u{2022}',
        "middot" => '\u{b7}',
        "dagger" => '\u{2020}',
        "Dagger" => '\u{2021}',
        "permil" => '\u{2030}',
        "prime" => '\u{2032}',
        "copy" => '\u{a9}',
        "reg" => '\u{ae}',
        "trade" => '\u{2122}',
        "deg" => '\u{b0}',
        "plusmn" => '\u{b1}',
        "times" => '\u{d7}',
        "divide" => '\u{f7}',
        "frac12" => '\u{bd}',
        "frac14" => '\u{bc}',
        "frac34" => '\u{be}',
        "sup2" => '\u{b2}',
        "sup3" => '\u{b3}',
        "micro" => '\u{b5}',
        "para" => '\u{b6}',
        "sect" => '\u{a7}',
        "cent" => '\u{a2}',
        "pound" => '\u{a3}',
        "yen" => '\u{a5}',
        "euro" => '\u{20ac}',
        "curren" => '\u{a4}',
        "iexcl" => '\u{a1}',
        "iquest" => '\u{bf}',
        "ordf" => '\u{aa}',
        "ordm" => '\u{ba}',
        "not" => '\u{ac}',
        "macr" => '\u{af}',
        "acute" => '\u{b4}',
        "uml" => '\u{a8}',
        "cedil" => '\u{b8}',
        "larr" => '\u{2190}',
        "uarr" => '\u{2191}',
        "rarr" => '\u{2192}',
        "darr" => '\u{2193}',
        "harr" => '\u{2194}',
        "hearts" => '\u{2665}',
        "check" => '\u{2713}',
        "star" => '\u{2606}',
        "Agrave" => 'À',
        "Aacute" => 'Á',
        "Acirc" => 'Â',
        "Atilde" => 'Ã',
        "Auml" => 'Ä',
        "Aring" => 'Å',
        "AElig" => 'Æ',
        "Ccedil" => 'Ç',
        "Egrave" => 'È',
        "Eacute" => 'É',
        "Ecirc" => 'Ê',
        "Euml" => 'Ë',
        "Igrave" => 'Ì',
        "Iacute" => 'Í',
        "Icirc" => 'Î',
        "Iuml" => 'Ï',
        "ETH" => 'Ð',
        "Ntilde" => 'Ñ',
        "Ograve" => 'Ò',
        "Oacute" => 'Ó',
        "Ocirc" => 'Ô',
        "Otilde" => 'Õ',
        "Ouml" => 'Ö',
        "Oslash" => 'Ø',
        "Ugrave" => 'Ù',
        "Uacute" => 'Ú',
        "Ucirc" => 'Û',
        "Uuml" => 'Ü',
        "Yacute" => 'Ý',
        "THORN" => 'Þ',
        "szlig" => 'ß',
        "agrave" => 'à',
        "aacute" => 'á',
        "acirc" => 'â',
        "atilde" => 'ã',
        "auml" => 'ä',
        "aring" => 'å',
        "aelig" => 'æ',
        "ccedil" => 'ç',
        "egrave" => 'è',
        "eacute" => 'é',
        "ecirc" => 'ê',
        "euml" => 'ë',
        "igrave" => 'ì',
        "iacute" => 'í',
        "icirc" => 'î',
        "iuml" => 'ï',
        "eth" => 'ð',
        "ntilde" => 'ñ',
        "ograve" => 'ò',
        "oacute" => 'ó',
        "ocirc" => 'ô',
        "otilde" => 'õ',
        "ouml" => 'ö',
        "oslash" => 'ø',
        "ugrave" => 'ù',
        "uacute" => 'ú',
        "ucirc" => 'û',
        "uuml" => 'ü',
        "yacute" => 'ý',
        "thorn" => 'þ',
        "yuml" => 'ÿ',
        "OElig" => 'Œ',
        "oelig" => 'œ',
        "Scaron" => 'Š',
        "scaron" => 'š',
        "Yuml" => 'Ÿ',
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markup_is_removed_and_hidden_content_dropped() {
        for (html, text) in [
            ("<p>one</p><p>two</p>", "one\n\ntwo"),
            ("a<br>b<br/><br />c", "a\nb\n\nc"),
            ("<div><div><div>deep</div></div></div>after", "deep\nafter"),
            ("<ul><li>first</li><li>second</li></ul>", "first\nsecond"),
            (
                "<table><tr><td>a</td><td>b</td></tr><tr><td>c</td></tr></table>",
                "a b\nc",
            ),
            ("  spaced \t\r\n  out  ", "spaced out"),
            ("<HEAD><TITLE>t</TITLE></HEAD><BODY>Upper</BODY>", "Upper"),
            ("<head><meta charset=utf-8>head text</head>shown", "shown"),
            // The first element that belongs in the body ends an open head.
            (
                "<!doctype html><html><head><title>T</title><p>42</p></html>",
                "42",
            ),
            ("<head><title>t</title><style>p{}</style><meta x><link y><base z><script>s</script><DIV>shown", "shown"),
            ("<head><title>t</title><span>one</span> <b>two</b>", "one two"),
            ("<head><title>t</title><br>shown", "shown"),
            ("<head><title>t</title><p>one</p></head>two", "one\n\ntwo"),
            ("<head><title><p>t</p></title><xml><o:a>hidden</o:a></xml></p>hidden<body>shown", "shown"),
            (
                "before<script type=\"x\">if (a < b) { c(\"</p>\") }</script>after",
                "beforeafter",
            ),
            ("<style>p{}</style><STYLE>x</Style >shown", "shown"),
            (
                "a<!-- <p>comment</p> -->b<!--[if mso]><xml>o</xml><![endif]-->c",
                "abc",
            ),
            ("<!DOCTYPE html><?xml version=\"1.0\"?>text", "text"),
            (
                "<a href=\"https://example.test/?a>b\" title='x>y'>link</a>",
                "link",
            ),
            ("<img src=\"https://example.test/i.png\" alt=\"alt\">", ""),
            ("1 < 2 and 3 <= 4", "1 < 2 and 3 <= 4"),
            ("unclosed <a href=\"never", "unclosed"),
            ("unclosed <script>hidden", "unclosed"),
            ("unclosed <!-- comment", "unclosed"),
            (
                "preview\u{34f}&#847;&zwnj;&nbsp;\u{200b}\u{feff}&shy;line",
                "preview line",
            ),
        ] {
            assert_eq!(to_text(html), text, "{html}");
        }
    }

    #[test]
    fn character_references_are_decoded() {
        for (html, text) in [
            ("&amp;&lt;&gt;&quot;&apos;", "&<>\"'"),
            ("&eacute;&Uuml;&szlig;&euro;&hellip;", "éÜß€…"),
            ("&#233;&#xE9;&#XE9;&#x1F600;", "ééé\u{1f600}"),
            ("&#150;&#x93;", "\u{2013}\u{201c}"),
            (
                "&#0;&#xD800;&#x110000;&#99999999999;",
                "\u{fffd}\u{fffd}\u{fffd}\u{fffd}",
            ),
            ("&amp &lt;b&gt", "& <b>"),
            ("&unknown; &; &# &#x; AT&T", "&unknown; &; &# &#x; AT&T"),
            ("&ampfoo;", "&ampfoo;"),
        ] {
            assert_eq!(to_text(html), text, "{html}");
        }
    }

    #[test]
    fn long_input_stops_just_past_the_body_cap() {
        let html = "<p>word</p>".repeat(caps::BODY_BYTES);
        let text = to_text(&html);
        assert!(text.len() > caps::BODY_BYTES);
        assert!(text.len() <= caps::BODY_BYTES + 8);
        // Ten thousand unclosed elements cost nothing extra.
        let nested = format!("{}text", "<div><span>".repeat(10_000));
        assert_eq!(to_text(&nested), "text");
    }
}
