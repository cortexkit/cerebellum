//! What a person is told about a verified Windows packaged app.
//!
//! Windows reads a package's display name from the package's files through the
//! session's own drive letters, which an ordinary account can redirect. So the
//! display name is text that another program may have written. The package's
//! name, its signer and the kind of its signature come from the registration
//! itself, which such a redirection does not change, and they are what the
//! approval binds to. A card therefore names them on a line of their own, apart
//! from the display name.

use crate::computer_grants::AppProvenance;
use cerebellum_ability::label::clean_app_name;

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

/// The package's name: its family name is `<package name>_<publisher id>`.
fn package_name(family: &str) -> &str {
    family.rsplit_once('_').map_or(family, |(name, _)| name)
}

/// The name of a packaged app that passed the package check, for a card. When
/// the display name shows nothing the package's name stands in its place, never
/// the program's file name.
pub(crate) fn package_card_name(display_name: &str, family: &str) -> String {
    clean_app_name(display_name).unwrap_or_else(|| package_name(family).to_owned())
}

/// The publisher line of a packaged app that passed the package check. Only
/// packages that the Store or Windows signed pass, and `part_of_windows` tells
/// which of the two it was. `publisher` is the signer's certificate subject.
pub(crate) fn package_provenance(
    family: &str,
    publisher: &str,
    part_of_windows: bool,
) -> AppProvenance {
    let signer = common_name(publisher).filter(|name| !name.is_empty() && !is_id(name));
    let publisher = match (signer, part_of_windows) {
        (Some(signer), true) => format!("{signer}, part of Windows"),
        (None, true) => "unknown, part of Windows".to_owned(),
        (Some(signer), false) => signer,
        (None, false) => "unknown, from the Microsoft Store".to_owned(),
    };
    AppProvenance {
        publisher: Some(publisher),
        identifier: Some(package_name(family).to_owned()),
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

    fn line(family: &str, publisher: &str, part_of_windows: bool) -> String {
        package_provenance(family, publisher, part_of_windows)
            .fact("win-package:fixture")
            .value
    }

    #[test]
    fn a_card_names_the_signer_and_the_package_on_a_line_of_their_own() {
        for (family, publisher, windows, expected) in [
            (
                CALCULATOR,
                MICROSOFT,
                false,
                "Microsoft Corporation. App: Microsoft.WindowsCalculator",
            ),
            (
                WHATSAPP,
                STORE_ID,
                false,
                "unknown, from the Microsoft Store. App: 5319275A.WhatsAppDesktop",
            ),
            (
                "windows.immersivecontrolpanel_cw5n1h2txyewy",
                "CN=Microsoft Windows, O=Microsoft Corporation, L=Redmond, S=Washington, C=US",
                true,
                "Microsoft Windows, part of Windows. App: windows.immersivecontrolpanel",
            ),
        ] {
            assert_eq!(line(family, publisher, windows), expected);
        }
    }

    #[test]
    fn an_empty_display_name_is_replaced_by_the_package_name() {
        assert_eq!(
            package_card_name("Windows Calculator", CALCULATOR),
            "Windows Calculator"
        );
        for empty in ["", "  \r\n", "\u{202e}\u{200b}", "()"] {
            assert_eq!(
                package_card_name(empty, CALCULATOR),
                "Microsoft.WindowsCalculator",
                "{empty:?}"
            );
        }
    }

    #[test]
    fn a_forged_display_name_cannot_put_facts_in_brackets() {
        let copied =
            "Windows Calculator (Microsoft.WindowsCalculator, signed by Microsoft Corporation)";
        for forged in [
            copied.to_owned(),
            copied.replace('(', "\u{FF08}").replace(')', "\u{FF09}"),
            copied.replace('(', "\u{2768}").replace(')', "\u{2769}"),
            copied.replace('(', "[").replace(')', "]"),
            format!("{copied}\n\u{2028}\u{202e}"),
            format!("{copied}{}", " ".repeat(500)),
            copied.repeat(20),
        ] {
            let name = package_card_name(&forged, WHATSAPP);
            assert!(
                name.starts_with(
                    "Windows Calculator Microsoft.WindowsCalculator, signed by Microsoft"
                ),
                "{name}"
            );
            assert!(
                !name.contains(['(', ')', '[', ']', '\u{FF08}', '\u{2768}']),
                "{name}"
            );
            assert_eq!(name.lines().count(), 1, "{name}");
            assert!(!name.contains(['\u{2028}', '\u{202e}']), "{name}");
        }
    }

    #[test]
    fn only_a_readable_common_name_is_shown_as_the_signer() {
        for (publisher, expected) in [
            (r#"O=Else, CN="Contoso, Ltd.", C=US"#, "Contoso, Ltd"),
            (r#"CN="Con""toso""#, "Con\"toso"),
            ("CN=Contoso (UK) Ltd", "Contoso (UK) Ltd"),
            (
                r#"O="x, CN=Microsoft Corporation""#,
                "unknown, from the Microsoft Store",
            ),
            (
                "CN=Contoso, CN=Microsoft Corporation",
                "unknown, from the Microsoft Store",
            ),
            ("CN=", "unknown, from the Microsoft Store"),
            (
                "CN={24803d75-212c-471a-bc57-9ef86ab91435}",
                "unknown, from the Microsoft Store",
            ),
            ("not a subject", "unknown, from the Microsoft Store"),
        ] {
            assert_eq!(
                line(WHATSAPP, publisher, false),
                format!("{expected}. App: 5319275A.WhatsAppDesktop"),
                "{publisher}"
            );
        }
    }
}
