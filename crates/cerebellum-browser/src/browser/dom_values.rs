//! Value masking for Chrome-serialized HTML, without reserializing unrelated bytes.

use std::borrow::Cow;
use std::ops::Range;

/// Runs in an isolated world on the capture root. Object arguments identify
/// filled nodes even after their input type or ARIA role changes.
pub(super) const MASK_IDENTITIES: &str = r#"function(...filled) {
    const protectedNodes = new Set(filled);
    // An inert document avoids running page custom-element constructors.
    const inert = this.ownerDocument.implementation.createHTMLDocument('');
    const copy = inert.importNode(this, true);
    function mask(original, clone) {
        if (protectedNodes.has(original)) {
            if (clone.nodeType === 1) {
                for (const attr of ['value', 'aria-label', 'title']) clone.removeAttribute(attr);
                clone.textContent = '';
            }
            return;
        }
        for (let i = 0; i < original.childNodes.length; i++) mask(original.childNodes[i], clone.childNodes[i]);
    }
    mask(this, copy);
    return copy.outerHTML;
}"#;

struct Attribute<'a> {
    name: &'a str,
    value: &'a str,
    replacement: Range<usize>,
    quoted: bool,
    has_value: bool,
}

struct Tag<'a> {
    name: &'a str,
    end: usize,
    closing: bool,
    attributes: Vec<Attribute<'a>>,
}

fn space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0c)
}

/// Tokenize a start/end tag, respecting quoted attribute values. Offsets refer
/// to the original markup so attributes not being masked remain byte-identical.
fn tag_at(markup: &str, start: usize) -> Option<Tag<'_>> {
    let bytes = markup.as_bytes();
    let mut at = start + 1;
    let closing = bytes.get(at) == Some(&b'/');
    at += usize::from(closing);
    if !bytes.get(at)?.is_ascii_alphabetic() {
        return None;
    }
    let name_start = at;
    while at < bytes.len() && !space(bytes[at]) && !matches!(bytes[at], b'/' | b'>') {
        at += 1;
    }
    let name = &markup[name_start..at];
    let mut attributes = Vec::new();
    while at < bytes.len() {
        if bytes[at] == b'>' {
            return Some(Tag {
                name,
                end: at + 1,
                closing,
                attributes,
            });
        }
        if space(bytes[at]) || bytes[at] == b'/' {
            at += 1;
            continue;
        }
        let name_start = at;
        while at < bytes.len() && !space(bytes[at]) && !matches!(bytes[at], b'=' | b'/' | b'>') {
            at += 1;
        }
        // An unexpected '=' still advances the tokenizer on malformed markup.
        if at == name_start {
            at += 1;
            continue;
        }
        let name_end = at;
        while at < bytes.len() && space(bytes[at]) {
            at += 1;
        }
        let has_value = bytes.get(at) == Some(&b'=');
        let mut quoted = false;
        let mut replacement = name_end..name_end;
        if has_value {
            at += 1;
            while at < bytes.len() && space(bytes[at]) {
                at += 1;
            }
            quoted = matches!(bytes.get(at), Some(b'\'' | b'"'));
            if quoted {
                let quote = bytes[at];
                at += 1;
                let value_start = at;
                while at < bytes.len() && bytes[at] != quote {
                    at += 1;
                }
                replacement = value_start..at;
                at += usize::from(at < bytes.len());
            } else {
                let value_start = at;
                while at < bytes.len() && !space(bytes[at]) && bytes[at] != b'>' {
                    at += 1;
                }
                replacement = value_start..at;
            }
        }
        attributes.push(Attribute {
            name: &markup[name_start..name_end],
            value: &markup[replacement.clone()],
            replacement,
            quoted,
            has_value,
        });
    }
    None
}

fn fixed_input_value(kind: &str) -> bool {
    ["button", "submit", "reset", "image", "checkbox", "radio"]
        .iter()
        .any(|allowed| kind.eq_ignore_ascii_case(allowed))
}

/// Raw text and RCDATA recognize their own end tag, not tags in their contents.
fn raw_end(markup: &str, mut at: usize, name: &str) -> usize {
    let bytes = markup.as_bytes();
    while let Some(next) = markup[at..].find('<') {
        at += next;
        let end = at + 2 + name.len();
        if bytes.get(at + 1) == Some(&b'/')
            && bytes
                .get(at + 2..end)
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(name.as_bytes()))
            && bytes
                .get(end)
                .is_some_and(|byte| space(*byte) || matches!(byte, b'/' | b'>'))
        {
            return at;
        }
        at += 1;
    }
    markup.len()
}

/// Script's legacy HTML-comment escapes can double-escape an inner `script`
/// tag. Its first closing tag then exits that escape, not the real element.
fn script_end(markup: &str, mut at: usize) -> usize {
    let bytes = markup.as_bytes();
    let mut escaped = false;
    let mut double_escaped = false;
    while at < bytes.len() {
        let rest = &bytes[at..];
        if !escaped && rest.starts_with(b"<!--") {
            escaped = true;
            at += 4;
            continue;
        }
        if escaped && rest.starts_with(b"-->") {
            escaped = false;
            double_escaped = false;
            at += 3;
            continue;
        }
        let closing = rest.starts_with(b"</");
        let prefix = if closing { 2 } else { 1 };
        let script_tag = rest.first() == Some(&b'<')
            && rest
                .get(prefix..prefix + 6)
                .is_some_and(|name| name.eq_ignore_ascii_case(b"script"))
            && rest
                .get(prefix + 6)
                .is_some_and(|byte| space(*byte) || matches!(byte, b'/' | b'>'));
        if script_tag {
            if closing {
                if !double_escaped {
                    return at;
                }
                double_escaped = false;
            } else if escaped {
                double_escaped = true;
            }
            at += prefix + 6;
        } else {
            at += 1;
        }
    }
    markup.len()
}

fn comment_end(markup: &str, start: usize) -> usize {
    let body = &markup[start + 4..];
    if body.starts_with('>') {
        return start + 5;
    }
    if body.starts_with("->") {
        return start + 6;
    }
    body.find("-->")
        .map(|at| at + 3)
        .into_iter()
        .chain(body.find("--!>").map(|at| at + 4))
        .min()
        .map_or(markup.len(), |end| start + 4 + end)
}

fn doctype_end(markup: &str, start: usize) -> usize {
    let mut quote = None;
    for (offset, byte) in markup.as_bytes()[start..].iter().copied().enumerate() {
        if quote == Some(byte) {
            quote = None;
        } else if quote.is_none() {
            if matches!(byte, b'\'' | b'"') {
                quote = Some(byte);
            } else if byte == b'>' {
                return start + offset + 1;
            }
        }
    }
    markup.len()
}

fn next_tag<'a>(markup: &'a str, at: &mut usize) -> Option<(usize, Tag<'a>)> {
    while let Some(next) = markup[*at..].find('<') {
        *at += next;
        let start = *at;
        if markup[start..].starts_with("<!--") {
            *at = comment_end(markup, start);
        } else if markup.as_bytes()[start..]
            .get(..9)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"<!doctype"))
        {
            *at = doctype_end(markup, start);
        } else if markup[start..].starts_with("<![CDATA[") {
            *at = markup[start + 9..]
                .find("]]>")
                .map_or(markup.len(), |end| start + 9 + end + 3);
        } else if markup[start..].starts_with("<!") || markup[start..].starts_with("<?") {
            *at = markup[start..]
                .find('>')
                .map_or(markup.len(), |end| start + end + 1);
        } else if let Some(tag) = tag_at(markup, start) {
            *at = tag.end;
            return Some((start, tag));
        } else {
            *at += 1;
        }
    }
    None
}

/// A parent's HTML can carry a child's inline document in `srcdoc` or a data
/// URL. When a child was withheld, show only the separately authorized child
/// captures and omission markers, not inline frame declarations.
#[doc(hidden)]
pub fn strip_frame_owners(markup: &str, strip: bool) -> Cow<'_, str> {
    if !strip {
        return Cow::Borrowed(markup);
    }
    let mut at = 0;
    let mut copied = 0;
    let mut output = String::new();
    while let Some((start, tag)) = next_tag(markup, &mut at) {
        if tag.closing {
            continue;
        }
        if tag.name.eq_ignore_ascii_case("iframe") || tag.name.eq_ignore_ascii_case("fencedframe") {
            output.push_str(&markup[copied..start]);
            at = raw_end(markup, at, tag.name);
            at = tag_at(markup, at).map_or(at, |close| close.end);
            copied = at;
        } else if tag.name.eq_ignore_ascii_case("frame") {
            output.push_str(&markup[copied..start]);
            copied = at;
        } else if tag.name.eq_ignore_ascii_case("script") {
            at = script_end(markup, at);
        } else if ["style", "title", "textarea", "xmp", "noembed", "noframes"]
            .iter()
            .any(|name| tag.name.eq_ignore_ascii_case(name))
        {
            at = raw_end(markup, at, tag.name);
        } else if tag.name.eq_ignore_ascii_case("plaintext") {
            break;
        }
    }
    if copied == 0 {
        Cow::Borrowed(markup)
    } else {
        output.push_str(&markup[copied..]);
        Cow::Owned(output)
    }
}

fn svg_body<'a>(markup: &'a str, at: &mut usize) -> (usize, Option<&'a str>) {
    let mut depth = 0usize;
    let mut svg_depth = 0usize;
    let mut title = None;
    while let Some((start, tag)) = next_tag(markup, at) {
        let svg = tag.name.eq_ignore_ascii_case("svg");
        if tag.closing {
            if svg && svg_depth == 0 {
                *at = start;
                return (start, title);
            }
            svg_depth -= usize::from(svg);
            depth = depth.saturating_sub(1);
            continue;
        }
        if markup[start..tag.end].ends_with("/>") {
            continue;
        }
        if tag.name.eq_ignore_ascii_case("title") {
            let end = raw_end(markup, tag.end, tag.name);
            if let Some(close) = tag_at(markup, end).filter(|close| close.closing) {
                if depth == 0 && title.is_none() && !markup[tag.end..end].contains('<') {
                    title = Some(&markup[start..close.end]);
                }
                *at = close.end;
                continue;
            }
        } else if tag.name.eq_ignore_ascii_case("script") {
            *at = script_end(markup, tag.end);
        }
        svg_depth += usize::from(svg);
        depth += 1;
    }
    (markup.len(), title)
}

/// Mask field values and omit SVG drawing data before HTML is displayed.
/// Comments, raw text and ordinary element text are copied unchanged; Chrome
/// has already escaped entities in attribute values. `noscript` remains
/// markup because it can contain real controls when scripting is disabled.
pub(super) fn mask_field_values(markup: &str) -> Cow<'_, str> {
    let mut changes = Vec::new();
    let mut at = 0;
    while let Some((start, tag)) = next_tag(markup, &mut at) {
        if tag.closing {
            continue;
        }
        if tag.name.eq_ignore_ascii_case("svg") && !markup[start..tag.end].ends_with("/>") {
            let (end, title) = svg_body(markup, &mut at);
            changes.push((tag.end..end, title.unwrap_or_default()));
        } else if tag.name.eq_ignore_ascii_case("input") {
            let kind = tag
                .attributes
                .iter()
                .find(|attr| attr.name.eq_ignore_ascii_case("type"));
            if !kind.is_some_and(|kind| fixed_input_value(kind.value)) {
                for attr in tag
                    .attributes
                    .iter()
                    .filter(|attr| attr.name.eq_ignore_ascii_case("value"))
                {
                    let masked = if attr.quoted {
                        "(hidden)"
                    } else if attr.has_value {
                        "\"(hidden)\""
                    } else {
                        "=\"(hidden)\""
                    };
                    changes.push((attr.replacement.clone(), masked));
                }
            }
        } else if tag.name.eq_ignore_ascii_case("textarea") {
            let end = raw_end(markup, at, tag.name);
            changes.push((at..end, "(hidden)"));
            at = end;
        } else if tag.name.eq_ignore_ascii_case("script") {
            at = script_end(markup, at);
        } else if ["style", "title", "xmp", "iframe", "noembed", "noframes"]
            .iter()
            .any(|name| tag.name.eq_ignore_ascii_case(name))
        {
            at = raw_end(markup, at, tag.name);
        } else if tag.name.eq_ignore_ascii_case("plaintext") {
            break;
        }
    }
    if changes.is_empty() {
        return Cow::Borrowed(markup);
    }
    let mut output = String::with_capacity(markup.len());
    let mut copied = 0;
    for (range, masked) in changes {
        output.push_str(&markup[copied..range.start]);
        output.push_str(masked);
        copied = range.end;
    }
    output.push_str(&markup[copied..]);
    Cow::Owned(output)
}

#[cfg(test)]
mod tests {
    use super::mask_field_values;

    #[test]
    fn attributes_are_tokenized_in_any_order_and_case() {
        assert_eq!(
            mask_field_values(
                r#"<INPUT VALUE="s&amp;&quot;&gt;é" data-note=">" TYPE="PASSWORD"/>"#
            ),
            r#"<INPUT VALUE="(hidden)" data-note=">" TYPE="PASSWORD"/>"#,
        );
        assert_eq!(
            mask_field_values(r#"<input value="Go &amp; send" TYPE="SuBmIt" />"#),
            r#"<input value="Go &amp; send" TYPE="SuBmIt" />"#,
        );
        assert_eq!(
            mask_field_values("<input value='secret' type=text>"),
            "<input value='(hidden)' type=text>"
        );
        assert_eq!(
            mask_field_values("<input value=secret />"),
            "<input value=\"(hidden)\" />"
        );
        assert_eq!(
            mask_field_values("<input value>"),
            "<input value=\"(hidden)\">"
        );
        assert_eq!(
            mask_field_values(r#"<input value="secret" type="unknown">"#),
            r#"<input value="(hidden)" type="unknown">"#
        );
        assert_eq!(
            mask_field_values("<input title=\"value='not a field'\">"),
            "<input title=\"value='not a field'\">"
        );
    }

    #[test]
    fn comments_and_raw_text_do_not_contain_field_tokens() {
        for tag in [
            "script", "style", "title", "xmp", "iframe", "noembed", "noframes",
        ] {
            let markup =
                format!(r#"<{tag}><input value="not-a-field"></{tag}><input value="secret">"#);
            let expected =
                format!(r#"<{tag}><input value="not-a-field"></{tag}><input value="(hidden)">"#);
            assert_eq!(mask_field_values(&markup), expected);
        }
        for comment in [
            r#"<!-- <input value="not-a-field"> -->"#,
            r#"<!-- <input value="not-a-field"> --!>"#,
            "<!-->",
            "<!--->",
        ] {
            let markup = format!(r#"{comment}<input value="secret">"#);
            assert_eq!(
                mask_field_values(&markup),
                format!(r#"{comment}<input value="(hidden)">"#)
            );
        }
        let text = r#"<plaintext><input value="not-a-field">"#;
        assert_eq!(mask_field_values(text), text);
    }

    #[test]
    fn textarea_content_is_masked_as_one_rcdata_token() {
        assert_eq!(
            mask_field_values(
                r#"<TEXTAREA rows="2">&lt;input value=&quot;secret&quot;&gt;é</TEXTAREA><input value="secret">"#
            ),
            r#"<TEXTAREA rows="2">(hidden)</TEXTAREA><input value="(hidden)">"#,
        );
        assert_eq!(
            mask_field_values("<textarea>secret</textareax>still secret</textarea>"),
            "<textarea>(hidden)</textarea>"
        );
        assert_eq!(
            mask_field_values("<textarea/>secret</textarea>"),
            "<textarea/>(hidden)</textarea>"
        );
        assert_eq!(
            mask_field_values("<textarea></textarea>"),
            "<textarea>(hidden)</textarea>"
        );
    }

    #[test]
    fn double_escaped_script_content_is_not_a_field() {
        let markup = concat!(
            r#"<script><!--<script><input value="not-a-field"></script>"#,
            r#"<input value="still-not-a-field">--></SCRIPT>"#,
            r#"<input value="secret">"#,
        );
        let expected = concat!(
            r#"<script><!--<script><input value="not-a-field"></script>"#,
            r#"<input value="still-not-a-field">--></SCRIPT>"#,
            r#"<input value="(hidden)">"#,
        );
        assert_eq!(mask_field_values(markup), expected);
    }

    #[test]
    fn document_declarations_are_not_field_start_tags() {
        let markup = concat!(
            "<!DOCTYPE html SYSTEM \"<input value='not-a-field'>\">",
            r#"<svg><![CDATA[> <input value="not-a-field">]]></svg>"#,
            r#"<input value="secret">"#,
        );
        let expected = concat!(
            "<!DOCTYPE html SYSTEM \"<input value='not-a-field'>\">",
            "<svg></svg>",
            r#"<input value="(hidden)">"#,
        );
        assert_eq!(mask_field_values(markup), expected);
    }

    #[test]
    fn noscript_can_contain_real_controls_when_scripting_is_disabled() {
        assert_eq!(
            mask_field_values(r#"<noscript><input value="secret"></noscript>"#),
            r#"<noscript><input value="(hidden)"></noscript>"#,
        );
    }
}
