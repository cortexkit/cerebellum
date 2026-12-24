//! Recognises the sentence in macOS's own permission windows, such as
//! "“Notes” would like to access files in your Downloads folder."
//!
//! Any program can put a window with any text next to those windows. macOS
//! keeps its sentences, per language, in a table, with `%@` where a name goes.
//! Only a text that fits one of them completely is a permission question. What
//! this module returns is put together from the table's sentence and the
//! cleaned names, so no other part of the window's text can get out.
//!
//! The caller reads the table. Nothing here touches a file or the system.

use crate::label::app_name_or_identity;

/// How the table's keys for the questions start; the rest names the service. The
/// second kind asks a program's way from a part of something to all of it. Other
/// keys, such as `REQUEST_ACCESS_FULL_`, are labels of buttons.
const QUESTION_KEYS: [&str; 2] = ["REQUEST_ACCESS_SERVICE_", "REQUEST_ACCESS_UPGRADE_"];

/// The longest name that is passed on, in characters.
pub const MAX_NAME_CHARS: usize = 64;

/// No question of macOS comes near this. It bounds the work on a text that
/// another program chose.
const MAX_TEXT_BYTES: usize = 4096;

/// One sentence of macOS's table.
pub struct TableEntry {
    /// The table's name for the language, such as `en` or `pt_BR`.
    pub language: String,
    pub key: String,
    pub sentence: String,
}

/// A text that macOS wrote to ask for a permission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionQuestion {
    /// macOS's name for the kind of permission, from the table's key, such as
    /// `kTCCServiceCalendar`.
    pub service: String,
    /// The program that asks. A few sentences name none.
    pub program: Option<String>,
    /// macOS's sentence with the cleaned names in it.
    pub sentence: String,
}

/// macOS's questions, in the order in which a text is compared with them.
#[derive(Default)]
pub struct PermissionSentences(Vec<Pattern>);

impl PermissionSentences {
    /// `preferred` are the person's languages, best first, as macOS names them
    /// (`de-DE`). Their sentences are tried before all others.
    pub fn new(table: impl IntoIterator<Item = TableEntry>, preferred: &[String]) -> Self {
        let mut patterns: Vec<_> = table
            .into_iter()
            .filter_map(|entry| {
                let service = QUESTION_KEYS
                    .iter()
                    .find_map(|start| entry.key.strip_prefix(start))?;
                let pattern = Pattern::parse(service, &entry.sentence)?;
                Some((
                    language_rank(&entry.language, preferred),
                    entry.key,
                    pattern,
                ))
            })
            .collect();
        patterns.sort_by(|(rank, key, _), (other_rank, other_key, _)| {
            (rank, key).cmp(&(other_rank, other_key))
        });
        Self(
            patterns
                .into_iter()
                .map(|(_, _, pattern)| pattern)
                .collect(),
        )
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The question that `text` asks, or `None` if it isn't one of macOS's.
    pub fn read(&self, text: &str) -> Option<PermissionQuestion> {
        if text.len() > MAX_TEXT_BYTES {
            return None;
        }
        self.0.iter().find_map(|pattern| pattern.read(text))
    }
}

/// Sorts the languages: first the person's, in their order, and among the
/// regions of one language the person's own region. The name comes last, so
/// that the order is always the same.
fn language_rank(language: &str, preferred: &[String]) -> (usize, bool, String) {
    let base = |name: &str| {
        name.split(['-', '_'])
            .next()
            .unwrap_or_default()
            .to_lowercase()
    };
    let position = preferred
        .iter()
        .position(|wanted| base(wanted) == base(language));
    let same_region = position.is_some_and(|at| {
        let mut wanted = preferred[at].split(['-', '_']);
        let mut named = language.split('_');
        wanted.next().is_some() && named.next().is_some() && wanted.next_back() == named.next()
    });
    (
        position.unwrap_or(preferred.len()),
        !same_region,
        language.to_owned(),
    )
}

struct Pattern {
    service: String,
    /// The fixed parts, one more than there are places for names.
    fixed: Vec<String>,
    /// For each place, which of the names stands there.
    places: Vec<usize>,
}

impl Pattern {
    /// `None` for a sentence that has another placeholder than one for a name:
    /// what macOS puts there is not known.
    fn parse(service: &str, sentence: &str) -> Option<Self> {
        let mut fixed = vec![String::new()];
        let mut places = Vec::new();
        let mut rest = sentence;
        while let Some(at) = rest.find('%') {
            fixed.last_mut()?.push_str(&rest[..at]);
            rest = &rest[at + 1..];
            if let Some(after) = rest.strip_prefix('%') {
                fixed.last_mut()?.push('%');
                rest = after;
                continue;
            }
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            let place = if digits == 0 {
                rest = rest.strip_prefix('@')?;
                places.len()
            } else {
                let number: usize = rest[..digits].parse().ok()?;
                rest = rest[digits..].strip_prefix("$@")?;
                // The numbers begin with one and name at most a few programs.
                number.checked_sub(1).filter(|place| *place < 8)?
            };
            places.push(place);
            fixed.push(String::new());
        }
        fixed.last_mut()?.push_str(rest);
        // A sentence that is nothing but a name would fit every text.
        if fixed.iter().all(|part| part.trim().is_empty()) {
            return None;
        }
        Some(Self {
            service: service.to_owned(),
            fixed,
            places,
        })
    }

    fn read(&self, text: &str) -> Option<PermissionQuestion> {
        let names = self.names(text)?;
        let cleaned: Vec<_> = names.iter().map(|name| clean_name(name)).collect();
        let mut sentence = self.fixed[0].clone();
        for (name, fixed) in cleaned.iter().zip(&self.fixed[1..]) {
            sentence.push_str(name);
            sentence.push_str(fixed);
        }
        let program = self.places.iter().position(|place| *place == 0);
        Some(PermissionQuestion {
            service: self.service.clone(),
            program: program.map(|at| cleaned[at].clone()),
            sentence,
        })
    }

    /// The names in `text`, in the order of their places. `None` if `text`
    /// doesn't fit from its first to its last character, or if it fits in more
    /// than one way: then a name holds a part of the sentence, and nobody can
    /// say where the name ends.
    fn names<'a>(&self, text: &'a str) -> Option<Vec<&'a str>> {
        let rest = text.strip_prefix(self.fixed[0].as_str())?;
        let mut fits = Vec::new();
        collect_fits(rest, &self.fixed[1..], &mut Vec::new(), &mut fits);
        fits.retain(|names| {
            // The same name stands wherever the sentence repeats its number.
            names.iter().zip(&self.places).all(|(name, place)| {
                self.places
                    .iter()
                    .position(|other| other == place)
                    .is_some_and(|first| names[first] == *name)
            })
        });
        match fits.len() {
            1 => fits.pop(),
            _ => None,
        }
    }
}

/// Every way to read `rest` as a name, the first of `fixed`, a name, the next
/// one, and so on. It stops after the second way, because one more changes
/// nothing.
fn collect_fits<'a>(
    rest: &'a str,
    fixed: &[String],
    names: &mut Vec<&'a str>,
    fits: &mut Vec<Vec<&'a str>>,
) {
    let Some((next, later)) = fixed.split_first() else {
        if rest.is_empty() {
            fits.push(names.clone());
        }
        return;
    };
    if later.is_empty() {
        if let Some(name) = rest.strip_suffix(next.as_str()) {
            if !name.is_empty() {
                names.push(name);
                fits.push(names.clone());
                names.pop();
            }
        }
        return;
    }
    // Two places next to each other can't be told apart.
    if next.is_empty() {
        return;
    }
    let mut from = 0;
    while let Some(at) = rest[from..].find(next.as_str()).map(|at| from + at) {
        if at > 0 {
            names.push(&rest[..at]);
            collect_fits(&rest[at + next.len()..], later, names, fits);
            names.pop();
            if fits.len() > 1 {
                return;
            }
        }
        from = at + rest[at..].chars().next().map_or(1, char::len_utf8);
    }
}

fn clean_name(name: &str) -> String {
    let name = app_name_or_identity(name, "");
    if name.chars().count() <= MAX_NAME_CHARS {
        return name;
    }
    let cut: String = name.chars().take(MAX_NAME_CHARS - 1).collect();
    format!("{}…", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &[(&str, &str, &str)] = &[
        (
            "en",
            "REQUEST_ACCESS_SERVICE_Downloads",
            "“%@” would like to access files in your Downloads folder.",
        ),
        (
            "en",
            "REQUEST_ACCESS_SERVICE_Control",
            "“%@” wants access to control “%@”. This allows changes in “%@”.",
        ),
        (
            "en",
            "REQUEST_ACCESS_SERVICE_Machines",
            "Allow the applications below to use 100%% of the network?",
        ),
        (
            "en",
            "REQUEST_ACCESS_UPGRADE_Calendar",
            "Allow “%@” full access to your calendar?",
        ),
        // Not a question, so a window with this text is no permission window.
        ("en", "TITLE_Downloads", "“%@” is happy."),
        ("en", "REQUEST_ACCESS_FULL_Calendar", "Allow Full Access"),
        (
            "de",
            "REQUEST_ACCESS_SERVICE_Downloads",
            "„%@“ möchte auf Dateien in deinem Ordner „Downloads“ zugreifen.",
        ),
        (
            "de",
            "REQUEST_ACCESS_SERVICE_Control",
            "„%2$@“ soll von „%1$@“ gesteuert werden.",
        ),
        (
            "fi",
            "REQUEST_ACCESS_SERVICE_Control",
            "%@ haluaa ohjata %[tt]@-appia.",
        ),
    ];

    fn sentences(preferred: &[&str]) -> PermissionSentences {
        PermissionSentences::new(
            TABLE.iter().map(|(language, key, sentence)| TableEntry {
                language: (*language).into(),
                key: (*key).into(),
                sentence: (*sentence).into(),
            }),
            &preferred
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>(),
        )
    }

    fn read(text: &str) -> Option<PermissionQuestion> {
        sentences(&["en-TR"]).read(text)
    }

    #[test]
    fn a_complete_sentence_gives_the_kind_the_program_and_the_same_sentence() {
        let text = "“ck-entorhinal” would like to access files in your Downloads folder.";
        assert_eq!(
            read(text),
            Some(PermissionQuestion {
                service: "Downloads".into(),
                program: Some("ck-entorhinal".into()),
                sentence: text.into(),
            })
        );
    }

    #[test]
    fn a_question_for_more_than_before_counts_and_the_label_of_a_button_does_not() {
        let question = read("Allow “Notes” full access to your calendar?").unwrap();
        assert_eq!(question.service, "Calendar");
        assert_eq!(question.program.as_deref(), Some("Notes"));
        assert_eq!(read("Allow Full Access"), None);
    }

    #[test]
    fn a_name_may_have_quotation_marks() {
        let text = "“My “best” tool” would like to access files in your Downloads folder.";
        let question = read(text).unwrap();
        assert_eq!(question.program.as_deref(), Some("My “best” tool"));
        assert_eq!(question.sentence, text);
    }

    #[test]
    fn a_sentence_with_two_names_keeps_them_apart() {
        let text = "“Terminal” wants access to control “Finder”. This allows changes in “Finder”.";
        let question = read(text).unwrap();
        assert_eq!(question.service, "Control");
        assert_eq!(question.program.as_deref(), Some("Terminal"));
        assert_eq!(question.sentence, text);
        // Numbered places: the program that asks stands second here.
        let text = "„Finder“ soll von „Terminal“ gesteuert werden.";
        let question = read(text).unwrap();
        assert_eq!(question.program.as_deref(), Some("Terminal"));
        assert_eq!(question.sentence, text);
    }

    #[test]
    fn a_name_that_holds_a_part_of_the_sentence_is_no_question() {
        assert_eq!(
            read(
                "“A” wants access to control “B” wants access to control “C”. \
                 This allows changes in “C”."
            ),
            None
        );
    }

    #[test]
    fn only_a_complete_fit_counts() {
        for text in [
            "",
            "“” would like to access files in your Downloads folder.",
            "“Tool” would like to access files in your Downloads folder. Password: 1234",
            "“Tool” would like to access files in your Downloads folder",
            "“Tool” would like to access files in your Downloads folder.\n",
            "“Tool” would like to access your bank account.",
            "Hello. “Tool” would like to access files in your Downloads folder.",
            // Only the questions of the table count, not its other texts.
            "“Tool” is happy.",
            // What macOS writes for `%[tt]@` is not known.
            "Tool haluaa ohjata Finder-appia.",
            "Tool haluaa ohjata %[tt]@-appia.",
        ] {
            assert_eq!(read(text), None, "{text:?}");
        }
        let long = "x".repeat(MAX_TEXT_BYTES);
        assert_eq!(
            read(&format!(
                "“{long}” would like to access files in your Downloads folder."
            )),
            None
        );
    }

    #[test]
    fn a_sentence_without_a_name_names_no_program() {
        let question = read("Allow the applications below to use 100% of the network?").unwrap();
        assert_eq!(question.program, None);
        assert_eq!(question.service, "Machines");
    }

    #[test]
    fn a_name_is_cleaned_and_at_most_sixty_four_characters_long() {
        let question = read(
            "“Tool\n(signed by Apple): \u{202e}ok” would like to access files in your Downloads folder.",
        )
        .unwrap();
        assert_eq!(question.program.as_deref(), Some("Tool signed by Apple ok"));
        assert_eq!(
            question.sentence,
            "“Tool signed by Apple ok” would like to access files in your Downloads folder."
        );
        for letter in ["x", "é"] {
            let question = read(&format!(
                "“{}” would like to access files in your Downloads folder.",
                letter.repeat(500)
            ))
            .unwrap();
            let program = question.program.unwrap();
            assert!(program.chars().count() <= MAX_NAME_CHARS, "{program}");
            assert!(program.ends_with('…'));
            assert!(!question.sentence.contains(&letter.repeat(MAX_NAME_CHARS)));
        }
        let hidden = read("“\u{200b}” would like to access files in your Downloads folder.");
        assert_eq!(
            hidden.unwrap().program.as_deref(),
            Some(crate::label::UNNAMED_APP)
        );
    }

    #[test]
    fn the_persons_languages_come_first_and_every_other_one_still_fits() {
        let german = "„Tool“ möchte auf Dateien in deinem Ordner „Downloads“ zugreifen.";
        for preferred in [&["de-DE"][..], &["en-US", "de"], &["tlh-QO"], &[]] {
            let question = sentences(preferred).read(german).unwrap();
            assert_eq!(question.sentence, german, "{preferred:?}");
        }
        // One text that fits in two languages, with another name in each.
        let table = [("aa", "%@ ok"), ("de", "Darf %@ ok")];
        let program = |preferred: &str| {
            PermissionSentences::new(
                table.map(|(language, sentence)| TableEntry {
                    language: language.into(),
                    key: "REQUEST_ACCESS_SERVICE_X".into(),
                    sentence: sentence.into(),
                }),
                &[preferred.to_owned()],
            )
            .read("Darf Tool ok")
            .unwrap()
            .program
            .unwrap()
        };
        assert_eq!(program("aa"), "Darf Tool");
        assert_eq!(program("de-AT"), "Tool");
        assert_eq!(program("tlh"), "Darf Tool");
        // Within one language, the person's own region.
        let ranks = |preferred: &str| {
            let preferred = [preferred.to_owned()];
            let mut names = ["zh_TW", "zh_CN", "aa", "zh_HK"];
            names.sort_by_key(|name| language_rank(name, &preferred));
            names[0]
        };
        assert_eq!(ranks("zh-Hans-CN"), "zh_CN");
        assert_eq!(ranks("zh-Hant-TW"), "zh_TW");
        assert_eq!(ranks("zh-Hant-HK"), "zh_HK");
    }

    #[test]
    fn without_a_table_there_is_no_question() {
        let none = PermissionSentences::new([], &["en".to_owned()]);
        assert!(none.is_empty());
        assert_eq!(
            none.read("“Tool” would like to access files in your Downloads folder."),
            None
        );
        let nothing_but_a_name = PermissionSentences::new(
            [TableEntry {
                language: "en".into(),
                key: "REQUEST_ACCESS_SERVICE_X".into(),
                sentence: "%@".into(),
            }],
            &[],
        );
        assert!(nothing_but_a_name.is_empty());
    }
}
