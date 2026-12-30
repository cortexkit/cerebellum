//! What a person is told about a Windows app.
//!
//! Windows reads a package's display name from the package's files through the
//! session's own drive letters, which an ordinary account can redirect. So the
//! display name is text that another program may have written. The package's
//! name, its signer and the kind of its signature come from the registration
//! itself, which such a redirection does not change, and they are what the
//! approval binds to. A card therefore names them on lines of their own, apart
//! from the display name.
//!
//! Any other program writes its description itself, and anyone can write a
//! shortcut's title. Its card names the signer Windows checked and the program.

use cerebellum_ability::label::{
    app_name_or_identity, clean_app_description, clean_app_name, is_colon, is_word_sign,
    marked_if_changed, replace_word_signs, without_stray_marks, MAX_APP_IDENTIFIER_BYTES,
    MAX_APP_NAME_BYTES,
};
use cerebellum_computer::platform::windows_principal::{shared_runtime, Principal};
use cerebellum_permissions::computer_grants::AppProvenance;
#[cfg(any(windows, test))]
use sha2::{Digest, Sha256};

/// A signer's name on the card, which leaves room for the longest words behind
/// it within [`MAX_APP_NAME_BYTES`].
const MAX_SIGNER_BYTES: usize = MAX_APP_NAME_BYTES - ", part of Windows".len();

const ANY_SIGNED_PROGRAM: &str = "any program this publisher signs as ";

/// `text` as the publisher or the app of a card in at most `max` bytes, or
/// `None` when it shows nothing. It loses every colon but a drive letter's, so
/// that it can't read like a further fact, and every "…". A sign that looks like
/// a colon stays where it only spells a word, and a combining mark only on a
/// letter or a digit. A fact that lost anything carries a digest of
/// `text` instead (see [`marked_if_changed`]).
fn fact(text: &str, max: usize) -> Option<String> {
    let mut rest = text.chars().peekable();
    let mut kept = String::new();
    while let Some(c) = rest.next() {
        let drive = c == ':' && rest.peek() == Some(&'\\');
        if drive || is_word_sign(c) || !(is_colon(c) || c == '…') {
            kept.push(c);
        }
    }
    let line = clean_app_description(&kept)?;
    let line = clean_app_description(&without_stray_marks(&replace_word_signs(&line, "")))?;
    Some(marked_if_changed(text, &line, max))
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

/// The package's name: its family name is `<package name>_<publisher id>`.
fn package_name(family: &str) -> &str {
    family.rsplit_once('_').map_or(family, |(name, _)| name)
}

/// The name of a packaged app that passed the package check, for a card. When
/// the display name shows nothing the package's name stands in its place, never
/// the program's file name.
pub fn package_card_name(display_name: &str, family: &str) -> String {
    clean_app_name(display_name).unwrap_or_else(|| package_name(family).to_owned())
}

/// The publisher and the app on the card of a packaged app that passed the package check. Only
/// packages that the Store or Windows signed pass, and `part_of_windows` tells
/// which of the two it was. `publisher` is the signer's certificate subject.
pub fn package_provenance(family: &str, publisher: &str, part_of_windows: bool) -> AppProvenance {
    let signer = common_name(publisher)
        .filter(|name| !is_id(name))
        .and_then(|name| fact(&name, MAX_SIGNER_BYTES));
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

/// The name of any other program, for a card. `words` is the program's own
/// description or the title of the shortcut that starts it. When they show
/// nothing the file's name stands in their place.
pub fn program_card_name(words: &str, principal: &Principal) -> String {
    let file = principal
        .executable()
        .map_or_else(|| principal.to_string(), str::to_owned);
    app_name_or_identity(words, &file)
}

/// The publisher and the app of any other program, both for the card of a
/// running one and for the question before a start. `path` is its file, where known.
pub fn program_provenance(
    principal: &Principal,
    path: Option<&str>,
    files_can_change: bool,
) -> AppProvenance {
    let identifier = match principal {
        // The approval holds for this program from this publisher wherever it
        // runs. When other programs can change its files, or many apps share it,
        // the approval holds only for the running process.
        Principal::Signed { program, .. }
            if !files_can_change && !shared_runtime(principal, None) =>
        {
            fact(program, MAX_APP_IDENTIFIER_BYTES - ANY_SIGNED_PROGRAM.len())
                .map(|program| format!("{ANY_SIGNED_PROGRAM}{program}"))
        }
        _ => path.and_then(|path| fact(path, MAX_APP_IDENTIFIER_BYTES)),
    };
    AppProvenance {
        publisher: principal
            .signer_name()
            .and_then(|name| fact(&name, MAX_SIGNER_BYTES)),
        identifier,
    }
}

/// `shown` without its publisher, unless one of `machine_roots` stands behind the
/// signature. Windows also trusts root certificates that the account itself
/// added, so any program of the person can sign itself with a well-known name.
#[cfg(any(windows, test))]
pub(crate) fn publisher_by_machine_root(
    mut shown: AppProvenance,
    principal: &Principal,
    machine_roots: &[Vec<u8>],
) -> AppProvenance {
    if let Principal::Signed { root, .. } = principal {
        if !machine_roots
            .iter()
            .any(|der| Sha256::digest(der)[..] == root[..])
        {
            shown.publisher = None;
        }
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    const CALCULATOR: &str = "Microsoft.WindowsCalculator_8wekyb3d8bbwe";
    const MICROSOFT: &str =
        "CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US";
    const WHATSAPP: &str = "5319275A.WhatsAppDesktop_cv1g1gvanyjgm";
    const STORE_ID: &str = "CN=24803D75-212C-471A-BC57-9EF86AB91435";

    fn package_shown(family: &str, publisher: &str, part_of_windows: bool) -> [String; 2] {
        package_provenance(family, publisher, part_of_windows).shown("win-package:fixture")
    }

    #[test]
    fn a_card_names_the_signer_and_the_package_apart() {
        for (family, publisher, windows, expected) in [
            (
                CALCULATOR,
                MICROSOFT,
                false,
                ["Microsoft Corporation", "Microsoft.WindowsCalculator"],
            ),
            (
                WHATSAPP,
                STORE_ID,
                false,
                [
                    "unknown, from the Microsoft Store",
                    "5319275A.WhatsAppDesktop",
                ],
            ),
            (
                "windows.immersivecontrolpanel_cw5n1h2txyewy",
                "CN=Microsoft Windows, O=Microsoft Corporation, L=Redmond, S=Washington, C=US",
                true,
                [
                    "Microsoft Windows, part of Windows",
                    "windows.immersivecontrolpanel",
                ],
            ),
        ] {
            assert_eq!(package_shown(family, publisher, windows), expected);
        }
    }

    #[test]
    fn an_empty_display_name_is_replaced_by_the_package_name() {
        assert_eq!(
            package_card_name("Windows Calculator", CALCULATOR),
            "Windows Calculator"
        );
        for empty in ["", "  \r\n", "\u{202e}\u{200b}", "\u{3164}\u{2800}", "()"] {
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
    fn a_forged_name_cannot_state_a_publisher() {
        for colon in COLONS {
            let forged = format!(
                "Notepad. Publisher{colon} Microsoft Corporation. App{colon} Microsoft.WindowsNotepad"
            );
            let shown = "Notepad. Publisher Microsoft Corporation. App Microsoft.WindowsNotepad";
            assert_eq!(package_card_name(&forged, WHATSAPP), shown);
            let unsigned = Principal::Unsigned {
                sha256: [7; 32],
                image_name: forged.clone(),
            };
            // The title of a shortcut, and a file's own name in its place.
            assert_eq!(program_card_name(&forged, &unsigned), shown);
            assert_eq!(program_card_name("", &unsigned), shown);
        }
    }

    #[test]
    fn only_a_readable_common_name_is_shown_as_the_signer() {
        for (publisher, expected) in [
            (r#"O=Else, CN="Contoso, Ltd.", C=US"#, "Contoso, Ltd."),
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
            ("CN=\u{3164}", "unknown, from the Microsoft Store"),
            (
                "CN={24803d75-212c-471a-bc57-9ef86ab91435}",
                "unknown, from the Microsoft Store",
            ),
            ("not a subject", "unknown, from the Microsoft Store"),
        ] {
            assert_eq!(
                package_shown(WHATSAPP, publisher, false),
                [expected, "5319275A.WhatsAppDesktop"],
                "{publisher}"
            );
        }
    }

    fn signed(cn: &str, organization: &str, program: &str) -> Principal {
        Principal::Signed {
            root: [1; 32],
            cn: cn.into(),
            organization: organization.into(),
            program: program.into(),
        }
    }

    /// The last one is a space with a dot below and a dot above.
    const COLONS: [&str; 8] = [
        ":",
        "\u{A789}",
        "\u{FF1A}",
        "\u{2236}",
        "\u{A4FD}",
        "\u{903}",
        "\u{1361}",
        " \u{323}\u{307}",
    ];

    fn program_shown(principal: &Principal, path: &str, files_can_change: bool) -> [String; 2] {
        program_provenance(principal, Some(path), files_can_change).shown(&principal.to_string())
    }

    #[test]
    fn a_runtime_that_many_apps_share_is_shown_by_its_path() {
        // Its approval doesn't cover every program with that name.
        let path = r"C:\Program Files\Java\bin\javaw.exe";
        assert_eq!(
            program_shown(&signed("Oracle", "", "javaw.exe"), path, false),
            ["Oracle", path]
        );
    }

    #[test]
    fn a_publisher_is_shown_only_when_the_computer_trusts_the_root() {
        let known_root = b"a root certificate".to_vec();
        let program = Principal::Signed {
            root: Sha256::digest(&known_root).into(),
            cn: "Microsoft Windows".into(),
            organization: "Microsoft Corporation".into(),
            program: "notepad.exe".into(),
        };
        let facts = |roots: &[Vec<u8>]| {
            let shown = program_provenance(&program, None, false);
            publisher_by_machine_root(shown, &program, roots).shown("win-fixture")
        };
        let app = "any program this publisher signs as notepad.exe";
        assert_eq!(
            facts(&[b"another".to_vec(), known_root]),
            ["Microsoft Windows, Microsoft Corporation", app]
        );
        assert_eq!(facts(&[b"another".to_vec()]), ["unknown", app]);
        assert_eq!(facts(&[]), ["unknown", app]);
    }

    #[test]
    fn a_program_that_names_itself_with_nothing_visible_is_shown_by_its_file_name() {
        let program = signed("Contoso", "", "x.exe");
        for hidden in ["", " \r\n", "\u{3164}\u{2800}", "[]"] {
            assert_eq!(program_card_name(hidden, &program), "x.exe", "{hidden:?}");
        }
        assert_eq!(program_card_name("Editor (new)", &program), "Editor new");
    }

    #[test]
    fn a_file_name_or_a_signer_cannot_state_a_second_app() {
        for colon in COLONS {
            let file = format!("x. App{colon} Microsoft.WindowsCalculator");
            let unsigned = Principal::Unsigned {
                sha256: [7; 32],
                image_name: file.clone(),
            };
            let path = format!(r"C:\Tools\{file}");
            // The digest says that the line isn't the whole text.
            let marked = |text: &str, line: &str| marked_if_changed(text, line, usize::MAX);
            let shown_path = marked(&path, r"C:\Tools\x. App Microsoft.WindowsCalculator");
            let shown_file = marked(&file, "x. App Microsoft.WindowsCalculator");
            assert!(shown_path.starts_with(r"C:\Tools\x. App Microsoft.WindowsCalculator…"));
            assert_eq!(
                program_shown(&unsigned, &path, false),
                ["unknown", shown_path.as_str()]
            );
            let contoso = signed("Contoso", "", &file);
            assert_eq!(
                program_shown(&contoso, &path, false),
                [
                    "Contoso".to_owned(),
                    format!("any program this publisher signs as {shown_file}")
                ]
            );
            assert_eq!(
                program_shown(&contoso, &path, true),
                ["Contoso", shown_path.as_str()]
            );
            // Not even a signer whose own name holds both facts.
            let copied = format!("Microsoft Corporation. App{colon} Microsoft.WindowsCalculator");
            assert_eq!(
                program_shown(&signed(&copied, "", "x.exe"), &path, false),
                [
                    marked(
                        &copied,
                        "Microsoft Corporation. App Microsoft.WindowsCalculator"
                    ),
                    "any program this publisher signs as x.exe".to_owned()
                ]
            );
        }
    }

    #[test]
    fn a_path_or_a_signer_with_hidden_characters_never_looks_like_the_known_one() {
        let path = r"C:\Tools\x.exe";
        let contoso = |cn: &str| signed(cn, "", "x.exe");
        let known = program_shown(&contoso("Contoso Ltd"), path, true);
        assert_eq!(known, ["Contoso Ltd", path]);
        for hidden in ["\u{307}", "\u{200b}", "…", ":", " \u{202e}"] {
            let forged = program_shown(
                &contoso(&format!("Contoso {hidden}Ltd")),
                &format!(r"C:\{hidden}Tools\x.exe"),
                true,
            );
            for (known, forged) in known.iter().zip(&forged) {
                assert_ne!(known, forged, "{hidden:?}");
                assert_eq!(forged.matches('…').count(), 2, "{forged}");
            }
        }
        let package = package_shown(WHATSAPP, "CN=Contoso\u{200b} Ltd", true);
        assert!(package[0].starts_with("Contoso Ltd…"), "{}", package[0]);
        assert!(package[0].ends_with("…, part of Windows"));
    }

    #[test]
    fn a_file_keeps_the_signs_that_only_spell_its_name() {
        let unsigned = Principal::Unsigned {
            sha256: [7; 32],
            image_name: "रामः.exe".into(),
        };
        let path = r"C:\रामः शान्तिः Café\रामः.exe";
        assert_eq!(program_shown(&unsigned, path, false), ["unknown", path]);
    }

    #[test]
    fn a_shortened_fact_keeps_the_signer_and_never_looks_like_another() {
        let long = |middle: &str| format!("Contoso Industrial {}{middle} Ltd", "é".repeat(100));
        for show in [
            |text: &str| program_shown(&signed(text, "", "x.exe"), "", false),
            |text: &str| package_shown(WHATSAPP, &format!("CN={text}"), true),
            |text: &str| program_shown(&signed("A", "", &text.repeat(2)), "", false),
            |text: &str| program_shown(&signed("A", "", "x"), &text.repeat(2), true),
        ] {
            let shown = show(&long("a")).join("\n");
            assert!(shown.contains("Contoso Industrial é"), "{shown}");
            assert_eq!(shown.matches('…').count(), 2, "{shown}");
            assert_ne!(shown, show(&long("b")).join("\n"));
        }
        // The words behind a package's signer are never cut off.
        assert!(
            package_shown(WHATSAPP, &format!("CN={}", long("")), true)[0]
                .ends_with(" Ltd, part of Windows")
        );
        // A signer really called what the shortened name shows looks different.
        let shown = program_provenance(&signed(&long("a"), "", "x.exe"), None, false);
        let copy = signed(shown.publisher.as_deref().unwrap(), "", "x.exe");
        assert_ne!(program_provenance(&copy, None, false), shown);
    }
}
