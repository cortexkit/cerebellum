//! What a card says: the English, and the same as facts from which an app makes the
//! sentences in the person's language.
//!
//! The English is made from the facts and never beside them. A text of ours is a
//! [`Phrase`] with typed values, and one arm of [`Phrase::english`] writes its English
//! from exactly these values. A text that somebody else chose is [`Said::as_written`].
//! So nothing can stand in the English that the facts don't say.
//!
//! The person allows what a card says. So the facts go along for the whole card or not
//! at all: without them, an app shows the English.

use std::fmt;
use std::time::Duration;

use cortexkit_causes::{
    As, Join, Phrase as SentPhrase, PhraseDefinition, Text, ThingOf, Value as SentValue, ValueSpec,
    ValueType,
};
use serde::{Serialize, Serializer};
use serde_json::{Map, Value};

use super::ConsentCard;

/// The largest `words` that Approvals takes, as JSON.
const MAX_WORDS_BYTES: usize = 262_144;

/// One text on a card. It serializes as its English.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Said {
    english: String,
    /// The same as facts, or `None` for a text that has no phrase yet.
    words: Option<Text>,
}

impl Said {
    /// A text that isn't ours and is shown as it is: a name, an address, an account.
    /// Never one of our own sentences, because nobody would translate it.
    pub(crate) fn as_written(text: impl Into<String>) -> Self {
        Self {
            english: text.into(),
            words: Some(Text::AsWritten),
        }
    }

    /// A text of ours that only exists in English, so its whole card goes without facts.
    /// The test `texts_without_a_phrase_are_counted` has the number of those left.
    pub(crate) fn no_phrase_yet(english: impl Into<String>) -> Self {
        Self {
            english: english.into(),
            words: None,
        }
    }

    /// Several sentences one after the other.
    pub(crate) fn sentences(parts: impl IntoIterator<Item = Self>) -> Self {
        Self::joined(Join::SENTENCES, " ", parts)
    }

    fn joined(join: &str, between: &str, parts: impl IntoIterator<Item = Self>) -> Self {
        let mut english = Vec::new();
        let mut words = Some(Vec::new());
        for part in parts {
            let word = part.words.map(|text| match text {
                // Inside a row, the text itself says what is shown as it is.
                Text::AsWritten => Text::written(part.english.clone()),
                text => text,
            });
            english.push(part.english);
            words = words.zip(word).map(|(mut words, word)| {
                words.push(word);
                words
            });
        }
        Self {
            english: english.join(between),
            words: words.map(|words| Text::joined(join, words)),
        }
    }

    #[cfg(test)]
    pub(crate) fn english(&self) -> &str {
        &self.english
    }

    /// The facts as they are sent, or `None` if they can't be: there's no phrase yet, a
    /// row has more than 32 parts, or a name is longer than a value can be.
    fn sent(&self) -> Option<Value> {
        let words = self.words.as_ref().filter(|words| words.check().is_ok())?;
        serde_json::to_value(words).ok()
    }
}

impl From<Phrase> for Said {
    fn from(phrase: Phrase) -> Self {
        Self {
            english: phrase.english(),
            words: Some(Text::Phrase(phrase.sent())),
        }
    }
}

impl Serialize for Said {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.english)
    }
}

/// Marks texts of a card that are kept as plain JSON and have no phrases yet. It's
/// counted like [`Said::no_phrase_yet`].
pub(crate) fn no_phrase_yet_in<T>(texts: T) -> T {
    texts
}

/// The entries of one object in `words`. An empty text needs none.
fn entries<'a>(
    texts: impl IntoIterator<Item = (&'static str, &'a Said)>,
) -> Option<Map<String, Value>> {
    texts
        .into_iter()
        .filter(|(_, said)| !said.english.is_empty())
        .map(|(member, said)| Some((member.to_owned(), said.sent()?)))
        .collect()
}

pub(super) fn of_fact(fact: &super::Fact) -> Option<Value> {
    entries([("label", &fact.label), ("value", &fact.value)]).map(Value::Object)
}

/// The facts of every text on the card, under the names that Approvals gives them, or
/// `None` if one text has none.
pub(super) fn of_card(card: &ConsentCard) -> Option<Value> {
    let mut words = entries([("title", &card.title), ("prompt", &card.prompt)])?;
    let target = entries([("label", &card.target.label)])?;
    words.insert("target".into(), Value::Object(target));
    if !card.facts.is_empty() {
        let facts = card.facts.iter().map(of_fact).collect::<Option<_>>()?;
        words.insert("facts".into(), Value::Array(facts));
    }
    let mut options = Map::new();
    for option in &card.grants {
        let mut texts = vec![("label", &option.label)];
        texts.extend(option.detail.iter().map(|text| ("detail", text)));
        texts.extend(option.local_label.iter().map(|text| ("local_label", text)));
        options.insert(option.id.clone(), Value::Object(entries(texts)?));
    }
    let decline = entries([("label", &card.decline.label)])?;
    options.insert(card.decline.id.clone(), Value::Object(decline));
    words.insert("options".into(), Value::Object(options));
    fitting(Value::Object(words))
}

/// `words` if Approvals takes that much.
pub(super) fn fitting(words: Value) -> Option<Value> {
    (words.to_string().len() <= MAX_WORDS_BYTES).then_some(words)
}

/// A kind of value that a phrase can hold.
trait PhraseValue {
    /// How the published list describes a value of this kind with this name.
    fn spec(name: &'static str) -> ValueSpec;
    /// The value as it's sent, or `None` if there's nothing to send.
    fn sent(&self) -> Option<SentValue>;
}

/// A value that isn't always there. The phrase has a wording without it.
impl<T: PhraseValue> PhraseValue for Option<T> {
    fn spec(name: &'static str) -> ValueSpec {
        T::spec(name).optional()
    }
    fn sent(&self) -> Option<SentValue> {
        self.as_ref().and_then(T::sent)
    }
}

/// A name or an address that somebody else chose, as the English shows it. The apps set
/// it apart from the sentence around it, so it can't pass for our words. Whoever makes
/// it has cleaned the text before; here nothing is changed any more.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Name(String);

impl Name {
    pub(crate) fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl PhraseValue for Name {
    fn spec(name: &'static str) -> ValueSpec {
        ValueSpec::new(name, ValueType::Name)
    }
    fn sent(&self) -> Option<SentValue> {
        Some(SentValue::name(&self.0))
    }
}

/// A Fonso with its cleaned name. An app prefers the name that it knows for the id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Fonso {
    pub id: String,
    pub name: String,
}

impl PhraseValue for Fonso {
    fn spec(name: &'static str) -> ValueSpec {
        ValueSpec::thing(name, ThingOf::FONSO)
    }
    fn sent(&self) -> Option<SentValue> {
        Some(SentValue::thing_named(&self.id, &self.name))
    }
}

impl PhraseValue for Duration {
    fn spec(name: &'static str) -> ValueSpec {
        ValueSpec::new(name, ValueType::Duration)
    }
    fn sent(&self) -> Option<SentValue> {
        u64::try_from(self.as_millis())
            .ok()
            .map(SentValue::duration)
    }
}

/// "30 minutes". A card only offers whole minutes.
fn minutes(time: &Duration) -> String {
    debug_assert_eq!(time.as_millis() % 60_000, 0);
    match time.as_secs() / 60 {
        1 => "1 minute".into(),
        minutes => format!("{minutes} minutes"),
    }
}

/// A value that is one of a few words. The apps have a wording for each.
macro_rules! choice {
    ($(#[$about:meta])* $name:ident { $($option:ident = $word:literal,)+ }) => {
        $(#[$about])*
        #[allow(dead_code, reason = "each operating system uses only some of them")]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) enum $name {
            $($option,)+
        }

        impl PhraseValue for $name {
            fn spec(name: &'static str) -> ValueSpec {
                ValueSpec::choice(name, [$($word,)+])
            }
            fn sent(&self) -> Option<SentValue> {
                Some(SentValue::choice(match self {
                    $(Self::$option => $word,)+
                }))
            }
        }
    };
}

choice! {
    /// Where a login is captured. Only Windows needs the sentence about backups.
    CaptureSystem {
        Any = "any",
        Windows = "windows",
    }
}

/// Each entry is `Name { value: Type } = "code", WHERE, "about": English`.
///
/// The compiler refuses an entry whose English doesn't use one of its values, because
/// the binding would be unused. So the person reads in English whatever is sent.
macro_rules! phrases {
    ($(
        $name:ident $({ $($value:ident: $kind:ty),+ })? = $code:literal, $place:ident,
            $about:literal: $english:expr,
    )+) => {
        /// The texts of ours that can stand on a card.
        #[allow(dead_code, reason = "each operating system uses only some of them")]
        #[derive(Clone, Debug, PartialEq, Eq)]
        pub(crate) enum Phrase {
            $($name $({ $($value: $kind),+ })?,)+
        }

        impl Phrase {
            pub(crate) fn english(&self) -> String {
                match self {
                    $(Self::$name $({ $($value),+ })? => String::from($english),)+
                }
            }

            fn sent(&self) -> SentPhrase {
                match self {
                    $(Self::$name $({ $($value),+ })? => with_values(
                        $code,
                        [$($((stringify!($value), $value.sent()),)+)?],
                    ),)+
                }
            }
        }

        /// The phrases as the published list has them.
        pub(crate) fn definitions() -> Vec<PhraseDefinition> {
            vec![$(
                PhraseDefinition::new($code, As::$place, $about)
                    $(.with_values([$(<$kind as PhraseValue>::spec(stringify!($value)),)+]))?,
            )+]
        }

        /// The names in the code, in the order of the list.
        #[cfg(test)]
        const NAMES: &[&str] = &[$(stringify!($name),)+];
    };
}

fn with_values<const N: usize>(code: &str, values: [(&str, Option<SentValue>); N]) -> SentPhrase {
    let values = values
        .into_iter()
        .filter_map(|(name, value)| Some((name, value?)));
    values.fold(SentPhrase::new(code), |phrase, (name, value)| {
        phrase.with_value(name, value)
    })
}

// Sorted by code. A code that a release has sent keeps its meaning and its values for
// good. What a yes allows, such as the app or the time, always stands in a value. The
// text before the colon is for those who write and translate the sentences.
phrases! {
    Account = "account", LABEL,
        "In front of the account that a login belongs to, such as \"work\".":
        "Account",
    Allow = "allow", BUTTON,
        "The answer that allows what the card asks, on a card with one such answer.":
        "Allow",
    AskToSaveLogin { site: Name } = "ask_to_save_login", SENTENCE,
        "The question on the card before the person signs in to a site in a new window, so that Fonsos can use that login later.":
        format!("Save your {site} login in the Credential Vault?"),
    Browser = "browser", LABEL,
        "In front of the browser that the card is about.":
        "Browser",
    DontAllow = "dont_allow", BUTTON,
        "The answer that turns down what the card asks.":
        "Don't allow",
    InANewEmptyWindow { system: CaptureSystem } = "in_a_new_empty_window", SENTENCE,
        "Where the person signs in when a login is saved. The word \"windows\" adds that on Windows the temporary folder of the sign-in can get into backups.":
        match system {
            CaptureSystem::Any => "Sign in in a new, empty browser window; your own browser is not touched",
            CaptureSystem::Windows => "Sign in in a new, empty browser window; your own browser is not touched. On Windows, the temporary sign-in folder isn't excluded from backup programs other than Windows' own, for the few minutes it exists.",
        },
    InYourLoginStore = "in_your_login_store", SENTENCE,
        "Where a saved login is kept: in the Credential Vault on this computer.":
        "Your CortexKit login store.",
    MaySignYouOutElsewhere = "may_sign_you_out_elsewhere", SENTENCE,
        "What saving a login can do to the person's other browsers.":
        "Some sites allow one sign-in at a time; signing in here may sign you out of this site in your other browsers.",
    OpenedAfterSignIn = "opened_after_sign_in", LABEL,
        "In front of the page that is opened as the person once they have signed in, to see whether the login works.":
        "Opened after sign-in",
    OtherBrowsers = "other_browsers", LABEL,
        "In front of what saving a login can do to the person's other browsers.":
        "Other browsers",
    SaveALogin = "save_a_login", TITLE,
        "The title of the card before the person signs in to a site so that the login can be saved.":
        "Save a login",
    SignInPage = "sign_in_page", LABEL,
        "In front of the address where the person will type their password.":
        "Sign-in page",
    Storage = "storage", LABEL,
        "In front of the place where a saved login is kept.":
        "Storage",
    TerminalRunsCommands { fonso: Option<Fonso> } = "terminal_runs_commands", SENTENCE,
        "What using a terminal means, on the card of a terminal and of the whole computer. Without a name it's any Fonso.":
        format!(
            "In a terminal, {} can run any command as you.",
            fonso.as_ref().map_or("a Fonso", |fonso| &fonso.name)
        ),
    UseAppForAWhile { app: Name, time: Duration } = "use_app_for_a_while", BUTTON,
        "The answer that lets a Fonso use this app for the given time.":
        format!("Use {app} for {}", minutes(time)),
}

#[cfg(test)]
mod tests;
