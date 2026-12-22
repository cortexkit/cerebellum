//! What a person is told a verified Windows packaged app is called.
//!
//! Windows reads a package's display name from the package's files through the
//! session's own drive letters, which an ordinary account can redirect. So the
//! display name is text that another program may have written. The package's
//! name, its signer and the kind of its signature come from the registration
//! itself, which such a redirection does not change, and they are what the
//! approval binds to. A card therefore always names them, in brackets behind
//! the display name.

use crate::browser::state_text::cap_chars;
use cerebellum_ability::package::{is_text_control, MAX_TITLE_CHARS};

/// Whether `c` is a bracket of any script: every Unicode character
/// classed as opening or closing punctuation, except the quotation marks among
/// them.
fn is_bracket(c: char) -> bool {
    matches!(c,
        '(' | ')' | '[' | ']' | '{' | '}'
        | '\u{0F3A}'..='\u{0F3D}' | '\u{169B}'..='\u{169C}' | '\u{2045}'..='\u{2046}'
        | '\u{207D}'..='\u{207E}' | '\u{208D}'..='\u{208E}' | '\u{2308}'..='\u{230B}'
        | '\u{2329}'..='\u{232A}' | '\u{2768}'..='\u{2775}' | '\u{27C5}'..='\u{27C6}'
        | '\u{27E6}'..='\u{27EF}' | '\u{2983}'..='\u{2998}' | '\u{29D8}'..='\u{29DB}'
        | '\u{29FC}'..='\u{29FD}' | '\u{2E22}'..='\u{2E29}' | '\u{2E55}'..='\u{2E5C}'
        | '\u{3008}'..='\u{3011}' | '\u{3014}'..='\u{301B}' | '\u{FD3E}'..='\u{FD3F}'
        | '\u{FE17}'..='\u{FE18}' | '\u{FE35}'..='\u{FE44}' | '\u{FE47}'..='\u{FE48}'
        | '\u{FE59}'..='\u{FE5E}' | '\u{FF08}'..='\u{FF09}' | '\u{FF3B}' | '\u{FF3D}'
        | '\u{FF5B}' | '\u{FF5D}' | '\u{FF5F}'..='\u{FF60}' | '\u{FF62}'..='\u{FF63}'
    )
}

/// `text` as one line of plain card text, under the rule for the titles that
/// ability cards show, and without brackets.
///
/// Removing the brackets is enough to keep a display name from imitating the
/// facts behind it: the only brackets left in a card's name are the pair that
/// [`package_card_name`] adds, so what stands between them is always true.
fn plain(text: &str) -> String {
    let visible: String = text
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|&c| !is_text_control(c) && !is_bracket(c))
        .collect();
    let line = visible.split_whitespace().collect::<Vec<_>>().join(" ");
    cap_chars(line, MAX_TITLE_CHARS)
}

/// The value of the only common name (`CN`) in a certificate subject such as
/// `CN=Contoso, O="Contoso, Ltd."`. A value with a separator in it is quoted,
/// and a quotation mark inside such a value is doubled.
fn common_name(subject: &str) -> Option<String> {
    let mut quoted = false;
    let mut found = None;
    for field in subject.split(|c| {
        quoted ^= c == '"';
        !quoted && matches!(c, ',' | ';' | '+')
    }) {
        let Some((key, value)) = field.split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("CN") {
            continue;
        }
        let value = value.trim();
        let value = value
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .map_or_else(|| value.to_owned(), |value| value.replace("\"\"", "\""));
        if found.replace(value).is_some() {
            return None;
        }
    }
    found
}

/// Whether `name` is only an ID. The Store gives most developers a certificate
/// whose common name is a random identifier (GUID), which tells a person nothing.
fn is_id(name: &str) -> bool {
    let digits = || name.chars().filter(|c| !matches!(c, '-' | '{' | '}'));
    digits().count() == 32 && digits().all(|c| c.is_ascii_hexdigit())
}

/// The name of a packaged app that passed the package check, for a card. Only
/// packages that the Store or Windows signed pass, and `part_of_windows` tells
/// which of the two it was.
///
/// `family` is the package's family name, `<package name>_<publisher id>`, and
/// `publisher` the signer's certificate subject. When the display name is
/// empty the package's name stands in its place, never the program's file name.
pub(crate) fn package_card_name(
    display_name: &str,
    family: &str,
    publisher: &str,
    part_of_windows: bool,
) -> String {
    let package = family.rsplit_once('_').map_or(family, |(name, _)| name);
    let signer = common_name(publisher)
        .filter(|name| !is_id(name))
        .map(|name| plain(&name))
        .filter(|name| !name.is_empty());
    let origin = match signer {
        _ if part_of_windows => "part of Windows".to_owned(),
        Some(signer) => format!("signed by {signer}"),
        None => "from the Microsoft Store".to_owned(),
    };
    let name = plain(display_name);
    if name.is_empty() || name == package {
        format!("{package} ({origin})")
    } else {
        format!("{name} ({package}, {origin})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CALCULATOR: &str = "Microsoft.WindowsCalculator_8wekyb3d8bbwe";
    const MICROSOFT: &str =
        "CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US";
    const WHATSAPP: &str = "5319275A.WhatsAppDesktop_cv1g1gvanyjgm";
    const STORE_ID: &str = "CN=24803D75-212C-471A-BC57-9EF86AB91435";

    #[test]
    fn a_card_names_the_package_and_its_signer_behind_the_display_name() {
        for (display, family, publisher, windows, expected) in [
            (
                "Windows Calculator",
                CALCULATOR,
                MICROSOFT,
                false,
                "Windows Calculator (Microsoft.WindowsCalculator, signed by Microsoft Corporation)",
            ),
            (
                "WhatsApp",
                WHATSAPP,
                STORE_ID,
                false,
                "WhatsApp (5319275A.WhatsAppDesktop, from the Microsoft Store)",
            ),
            (
                "Settings",
                "windows.immersivecontrolpanel_cw5n1h2txyewy",
                "CN=Microsoft Windows, O=Microsoft Corporation, L=Redmond, S=Washington, C=US",
                true,
                "Settings (windows.immersivecontrolpanel, part of Windows)",
            ),
        ] {
            assert_eq!(
                package_card_name(display, family, publisher, windows),
                expected
            );
        }
    }

    #[test]
    fn an_empty_display_name_is_replaced_by_the_package_name() {
        for empty in ["", "  \r\n", "\u{202e}\u{200b}", "()"] {
            assert_eq!(
                package_card_name(empty, CALCULATOR, MICROSOFT, false),
                "Microsoft.WindowsCalculator (signed by Microsoft Corporation)",
                "{empty:?}"
            );
            assert_eq!(
                package_card_name(empty, WHATSAPP, STORE_ID, false),
                "5319275A.WhatsAppDesktop (from the Microsoft Store)",
                "{empty:?}"
            );
        }
    }

    #[test]
    fn a_forged_display_name_cannot_imitate_the_facts_in_the_brackets() {
        let copied =
            "Windows Calculator (Microsoft.WindowsCalculator, signed by Microsoft Corporation)";
        let facts = " (5319275A.WhatsAppDesktop, from the Microsoft Store)";
        for forged in [
            copied.to_owned(),
            copied.replace('(', "\u{FF08}").replace(')', "\u{FF09}"),
            copied.replace('(', "\u{2768}").replace(')', "\u{2769}"),
            copied.replace('(', "[").replace(')', "]"),
            format!("{copied}\n\u{2028}\u{202e}"),
            format!("{copied}{}", " ".repeat(500)),
            copied.repeat(20),
        ] {
            let card = package_card_name(&forged, WHATSAPP, STORE_ID, false);
            let name = card
                .strip_suffix(facts)
                .expect("the true package and origin end the name");
            assert!(name.starts_with("Windows Calculator Microsoft.WindowsCalculator,"));
            assert!(!name.contains(is_bracket), "{card}");
            assert!(name.chars().count() <= MAX_TITLE_CHARS, "{card}");
            assert!(!card.contains(is_text_control), "{card}");
            assert_eq!(card.lines().count(), 1, "{card}");
            assert!(!card.contains('\u{2028}'), "{card}");
        }
    }

    #[test]
    fn only_a_readable_common_name_is_shown_as_the_signer() {
        for (publisher, expected) in [
            (
                r#"O=Else, CN="Contoso, Ltd.", C=US"#,
                "signed by Contoso, Ltd.",
            ),
            (r#"CN="Con""toso""#, "signed by Con\"toso"),
            // A bracket in the signer's name could end the bracketed facts early.
            ("CN=Contoso (UK) Ltd", "signed by Contoso UK Ltd"),
            (
                r#"O="x, CN=Microsoft Corporation""#,
                "from the Microsoft Store",
            ),
            (
                "CN=Contoso, CN=Microsoft Corporation",
                "from the Microsoft Store",
            ),
            ("CN=", "from the Microsoft Store"),
            (
                "CN={24803d75-212c-471a-bc57-9ef86ab91435}",
                "from the Microsoft Store",
            ),
            ("not a subject", "from the Microsoft Store"),
        ] {
            assert_eq!(
                package_card_name("App", WHATSAPP, publisher, false),
                format!("App (5319275A.WhatsAppDesktop, {expected})"),
                "{publisher}"
            );
        }
    }
}
