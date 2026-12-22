//! What a person is told a Windows app is called.
//!
//! The name an app goes by is the app's own words. A program writes its
//! description itself, anyone can write a shortcut's title, and Windows reads a
//! package's display name from the package's files through the session's own
//! drive letters, which an ordinary account can redirect. What an approval
//! binds to comes from Windows instead: the package or program file, its
//! signer, and whether other programs can change the file. A card therefore
//! always names those facts, in brackets behind the app's own words.

use crate::browser::state_text::cap_chars;
use cerebellum_ability::label::{clean_app_description, cut_label, MAX_LABEL_BYTES};
use cerebellum_ability::package::{is_text_control, MAX_TITLE_CHARS};
use cerebellum_computer::platform::windows_principal::Principal;
use sha2::{Digest, Sha256};

/// The longest name on a card, which leaves room for the longest option label
/// around it.
const MAX_CARD_NAME_BYTES: usize = MAX_LABEL_BYTES - "Allow in  for 30 minutes".len();

/// The room that the facts always leave for the app's own words.
const MIN_WORDS_BYTES: usize = 25;
const MAX_FACTS_BYTES: usize = MAX_CARD_NAME_BYTES - MIN_WORDS_BYTES - " ()".len();

/// How long a package or file name and a signer may be when the facts are
/// longer than [`MAX_FACTS_BYTES`]. No package name is longer than 50.
const MAX_PROGRAM_BYTES: usize = 50;
const MAX_SIGNER_BYTES: usize = 56;

const _: () = assert!(
    "program , files can be changed, signed by ".len() + MAX_PROGRAM_BYTES + MAX_SIGNER_BYTES
        <= MAX_FACTS_BYTES
);

/// How a name says that other programs can change the app's file.
pub(crate) const FILES_CAN_BE_CHANGED: &str = "files can be changed";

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

/// Whether `c` is a comma of any script, or looks exactly like one.
fn is_comma(c: char) -> bool {
    matches!(c,
        ',' | '\u{055D}' | '\u{060C}' | '\u{07F8}' | '\u{1363}' | '\u{1802}' | '\u{1808}'
        | '\u{201A}' | '\u{2E32}' | '\u{2E34}' | '\u{2E41}' | '\u{2E49}' | '\u{2E4C}'
        | '\u{3001}' | '\u{A4F9}' | '\u{A4FE}' | '\u{A60D}' | '\u{A6F5}'
        | '\u{FE10}'..='\u{FE11}' | '\u{FE50}'..='\u{FE51}' | '\u{FF0C}' | '\u{FF64}'
        | '\u{1DA87}'
    )
}

/// `text` as one line of plain card text, without brackets and without
/// characters that show nothing or change the direction of the text.
///
/// Removing the brackets is enough to keep an app's own words from imitating
/// the facts behind them: the only brackets left in a card's name are the pair
/// that [`with_facts`] adds, so what stands between them is always true.
pub(super) fn plain(text: &str) -> String {
    let visible: String = text
        .chars()
        .filter(|&c| !is_bracket(c) && (c.is_whitespace() || !is_text_control(c)))
        .collect();
    clean_app_description(&visible).unwrap_or_default()
}

/// A file name or a part of a signer's name as one of the facts. It loses the
/// comma, which separates the facts, and the "…" that marks a shortened one.
fn fact(text: &str) -> String {
    plain(&text.replace(|c| is_comma(c) || c == '…', ""))
}

/// `text` within `max` bytes. A longer one ends with a digest of all of it,
/// so another text with the same beginning never looks the same.
fn shortened(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let digest = Sha256::digest(text);
    let end: String = digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{}…{end}", cut_label(text, max - "…".len() - end.len()))
}

/// The app's own `words` with the facts behind them in brackets, in at most
/// [`MAX_CARD_NAME_BYTES`]. The words are cut first. Only facts that are too
/// long by themselves are shortened.
///
/// `program` is the package's or file's name with `kind` before it. `state`
/// is fixed text, and `signer` comes last: a signer's name can then hold any
/// separator without reading as another fact.
fn with_facts(words: &str, kind: &str, program: &str, state: &str, signer: &str) -> String {
    let words = cap_chars(plain(words), MAX_TITLE_CHARS);
    let whole = [kind, program, ", ", state, signer].concat().len() <= MAX_FACTS_BYTES;
    let [program, signer] = [(program, MAX_PROGRAM_BYTES), (signer, MAX_SIGNER_BYTES)]
        .map(|(text, max)| shortened(text, if whole { text.len() } else { max }));
    // Only a package's name can stand alone before the brackets. A program
    // chooses its file name, so that always stays marked as one inside them.
    if kind.is_empty() && (words.is_empty() || words == program) {
        return format!("{program} ({state}{signer})");
    }
    let facts = format!("{kind}{program}, {state}{signer}");
    let words = if words.is_empty() { program } else { words };
    let room = MAX_CARD_NAME_BYTES - facts.len() - " ()".len();
    if words.len() <= room {
        return format!("{words} ({facts})");
    }
    format!("{}… ({facts})", cut_label(&words, room - "…".len()))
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
/// `publisher` the signer's certificate subject. When the display name shows
/// nothing the package's name stands in its place, never the program's file
/// name.
pub(crate) fn package_card_name(
    display_name: &str,
    family: &str,
    publisher: &str,
    part_of_windows: bool,
) -> String {
    let signer = common_name(publisher)
        .filter(|name| !is_id(name))
        .map(|name| plain(&name.replace('…', "")))
        .filter(|name| !name.is_empty());
    let (state, signer) = match signer {
        _ if part_of_windows => ("part of Windows", String::new()),
        Some(signer) => ("signed by ", signer),
        None => ("from the Microsoft Store", String::new()),
    };
    with_facts(display_name, "", package_name(family), state, &signer)
}

fn package_name(family: &str) -> &str {
    family.rsplit_once('_').map_or(family, |(name, _)| name)
}

/// The name of any other program, for a card. `words` is the program's own
/// description or the title of the shortcut that starts it, and
/// `files_can_change` whether other programs can change its file.
///
/// The file name comes from `principal`, because that is the one an approval
/// covers: a signed program keeps it when its file is renamed.
pub(crate) fn program_card_name(
    words: &str,
    principal: &Principal,
    files_can_change: bool,
) -> String {
    let (program, signer) = match principal {
        Principal::Signed {
            cn,
            organization,
            program,
            ..
        } => {
            let mut names = vec![fact(cn), fact(organization)];
            names.retain(|name| !name.is_empty());
            names.dedup();
            if names.is_empty() {
                names.push("a publisher without a readable name".to_owned());
            }
            (program, names.join(", "))
        }
        Principal::Unsigned { image_name, .. } => (image_name, String::new()),
        // The package check supplies the signer. Without it, say so.
        Principal::Packaged { family, .. } => {
            return with_facts(words, "", package_name(family), "signer unknown", "")
        }
    };
    let program = Some(fact(program))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "without a readable name".to_owned());
    let mut state = String::new();
    if files_can_change {
        state = format!("{FILES_CAN_BE_CHANGED}, ");
    }
    state += if signer.is_empty() {
        "not signed"
    } else {
        "signed by "
    };
    with_facts(words, "program ", &program, &state, &signer)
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
        for empty in ["", "  \r\n", "\u{202e}\u{200b}", "\u{3164}\u{2800}", "()"] {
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

    fn signed(cn: &str, organization: &str, program: &str) -> Principal {
        Principal::Signed {
            root: [1; 32],
            cn: cn.into(),
            organization: organization.into(),
            program: program.into(),
        }
    }

    fn unsigned(image_name: &str) -> Principal {
        Principal::Unsigned {
            sha256: [7; 32],
            image_name: image_name.into(),
        }
    }

    #[test]
    fn a_card_names_the_program_its_signer_and_changeable_files() {
        let slack = signed(
            "Slack Technologies, LLC",
            "Slack Technologies, LLC",
            "slack.exe",
        );
        for (words, principal, files_can_change, expected) in [
            (
                "Notepad",
                unsigned("x.exe"),
                false,
                "Notepad (program x.exe, not signed)",
            ),
            (
                "Notepad",
                unsigned("x.exe"),
                true,
                "Notepad (program x.exe, files can be changed, not signed)",
            ),
            (
                "Slack",
                slack.clone(),
                false,
                "Slack (program slack.exe, signed by Slack Technologies LLC)",
            ),
            (
                "Slack",
                slack.clone(),
                true,
                "Slack (program slack.exe, files can be changed, signed by Slack Technologies LLC)",
            ),
            (
                "Editor",
                signed("Ada", "Example", "editor.exe"),
                false,
                "Editor (program editor.exe, signed by Ada, Example)",
            ),
            (
                "Editor",
                signed("\u{3164}", "", "\u{3164}"),
                false,
                "Editor (program without a readable name, signed by a publisher without a readable name)",
            ),
            (
                "Calculator",
                Principal::Packaged {
                    family: CALCULATOR.into(),
                    application: "App".into(),
                },
                false,
                "Calculator (Microsoft.WindowsCalculator, signer unknown)",
            ),
        ] {
            assert_eq!(
                program_card_name(words, &principal, files_can_change),
                expected
            );
        }
        for hidden in ["", " \r\n", "\u{3164}\u{2800}", "[]"] {
            assert_eq!(
                program_card_name(hidden, &slack, false),
                "slack.exe (program slack.exe, signed by Slack Technologies LLC)",
                "{hidden:?}"
            );
        }
    }

    /// Everything a program can choose, put into every place it can choose:
    /// its description or shortcut title, and its file name.
    #[test]
    fn no_program_can_show_the_name_of_an_app_with_other_facts() {
        let store = package_card_name("Windows Calculator", CALCULATOR, MICROSOFT, false);
        let windows = package_card_name("Windows Calculator", CALCULATOR, MICROSOFT, true);
        let notepad = signed("Microsoft Corporation", "", "notepad.exe");
        let real = [
            store.clone(),
            windows,
            package_card_name("", CALCULATOR, MICROSOFT, false),
            package_card_name("", WHATSAPP, STORE_ID, false),
            program_card_name("Notepad", &notepad, false),
            program_card_name("Notepad", &unsigned("notepad.exe"), false),
        ];
        let mut chosen = vec![
            "Microsoft.WindowsCalculator".to_owned(),
            "Microsoft.WindowsCalculator, signed by Microsoft Corporation".to_owned(),
            "x.exe, signed by Microsoft Corporation) (y.exe".to_owned(),
            "x.exe\u{FF0C} signed by Microsoft Corporation\u{FF09}".to_owned(),
        ];
        for name in &real {
            chosen.push(name.clone());
            chosen.push(name.replace('(', "\u{FF08}").replace(')', "\u{FF09}"));
            chosen.push(format!("{name}{}", " ".repeat(500)));
            chosen.push(name.split_once(" (").unwrap().0.to_owned());
        }
        for words in &chosen {
            for file in &chosen {
                for (principal, files_can_change) in [
                    (unsigned(file), false),
                    (unsigned(file), true),
                    (signed("Contoso", "", file), false),
                    (signed("Contoso, Microsoft Corporation", "", file), true),
                    (notepad.clone(), true),
                ] {
                    let card = program_card_name(words, &principal, files_can_change);
                    assert!(!real.contains(&card), "{card}");
                    // The only brackets hold the facts, separated by commas.
                    let (words, facts) = card.split_once(" (").unwrap();
                    let facts = facts.strip_suffix(')').unwrap();
                    assert!(!words.contains(is_bracket), "{card}");
                    assert!(!facts.contains(is_bracket), "{card}");
                    let mut facts = facts.split(", ");
                    let program = facts.next().unwrap();
                    assert!(program.starts_with("program "), "{card}");
                    assert!(!program.contains(is_comma), "{card}");
                    if files_can_change {
                        assert_eq!(facts.next(), Some(FILES_CAN_BE_CHANGED), "{card}");
                    }
                    let signer = match &principal {
                        Principal::Signed { cn, .. } => {
                            format!("signed by {}", cn.replace(',', ""))
                        }
                        _ => "not signed".to_owned(),
                    };
                    assert_eq!(facts.next(), Some(signer.as_str()), "{card}");
                    assert_eq!(facts.next(), None, "{card}");
                }
            }
        }
        // Nor can the facts of one program read as those of another.
        let mut seen = std::collections::BTreeSet::new();
        for (cn, organization, files_can_change) in [
            ("Contoso", "", false),
            ("Contoso", "", true),
            ("files can be changed", "Contoso", false),
            ("Contoso", "files can be changed", false),
            ("Contoso, files can be changed", "", false),
        ] {
            let principal = signed(cn, organization, "x.exe");
            assert!(seen.insert(program_card_name("App", &principal, files_can_change)));
        }
    }

    #[test]
    fn a_long_name_loses_the_apps_own_words_before_any_fact() {
        let long = "é".repeat(300);
        let fits = |card: &str| format!("Allow in {card} for 30 minutes").len() <= MAX_LABEL_BYTES;
        for (card, facts) in [
            (
                program_card_name(&long, &unsigned(&format!("{}.exe", "f".repeat(100))), true),
                format!(
                    "… (program {}.exe, files can be changed, not signed)",
                    "f".repeat(100)
                ),
            ),
            (
                package_card_name(
                    &long,
                    &format!("{}_8wekyb3d8bbwe", "p".repeat(50)),
                    &format!("CN={}", "s".repeat(64)),
                    false,
                ),
                format!("… ({}, signed by {})", "p".repeat(50), "s".repeat(64)),
            ),
        ] {
            assert!(card.starts_with("ééé"), "{card}");
            assert!(card.ends_with(&facts), "{card}");
            assert!(fits(&card), "{} bytes: {card}", card.len());
        }
        // Facts that are too long by themselves keep the start of the signer.
        let cn = "Contoso Industrial Automation and Robotics";
        let endless = "f".repeat(255);
        let card = |end: &str, file: &str| {
            program_card_name(&long, &signed(cn, &format!("{long}{end}"), file), true)
        };
        let first = card("a", &endless);
        assert!(fits(&first), "{} bytes: {first}", first.len());
        assert!(first.starts_with("ééé"), "{first}");
        assert!(
            first.contains(", files can be changed, signed by Contoso Industrial Automation"),
            "{first}"
        );
        // Another signer or file with the same beginning looks different, and
        // so does one that is really called what a shortened name shows.
        assert_ne!(first, card("b", &endless));
        assert_ne!(first, card("a", &format!("{endless}f")));
        let facts = first.split_once("(program ").unwrap().1;
        let (file, rest) = facts.split_once(", files").unwrap();
        let signer = rest
            .split_once("signed by ")
            .unwrap()
            .1
            .trim_end_matches(')');
        assert_ne!(first, card("a", file));
        let copied = program_card_name(&long, &signed(signer, "", &endless), true);
        assert!(
            !copied.ends_with(&format!("signed by {signer})")),
            "{copied}"
        );
    }
}
