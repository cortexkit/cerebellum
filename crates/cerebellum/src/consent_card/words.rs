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
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

    /// Several texts, each on a line of its own.
    pub(crate) fn lines(parts: impl IntoIterator<Item = Self>) -> Self {
        Self::joined(Join::LINES, "\n", parts)
    }

    fn joined(join: &str, between: &str, parts: impl IntoIterator<Item = Self>) -> Self {
        let mut parts: Vec<_> = parts.into_iter().collect();
        if parts.len() == 1 {
            return parts.remove(0);
        }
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

/// Several names or addresses, such as the sites on a card. A list can only name 20.
/// With more, the card has no facts, because an app would say "and 3 more" where the
/// person has to see what they allow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Names(Vec<String>);

impl Names {
    /// `None` for no names at all.
    pub(crate) fn any(names: Vec<String>) -> Option<Self> {
        (!names.is_empty()).then_some(Self(names))
    }
}

/// "a", "a and b" or "a, b and c".
impl fmt::Display for Names {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0[..] {
            [] => Ok(()),
            [only] => f.write_str(only),
            [head @ .., last] => write!(f, "{} and {last}", head.join(", ")),
        }
    }
}

impl PhraseValue for Names {
    fn spec(name: &'static str) -> ValueSpec {
        ValueSpec::new(name, ValueType::Names)
    }
    fn sent(&self) -> Option<SentValue> {
        Some(SentValue::names(self.0.clone(), self.0.len() as u64))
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

impl PhraseValue for SystemTime {
    fn spec(name: &'static str) -> ValueSpec {
        ValueSpec::new(name, ValueType::Time)
    }
    fn sent(&self) -> Option<SentValue> {
        let since = self.duration_since(UNIX_EPOCH).ok()?;
        u64::try_from(since.as_millis()).ok().map(SentValue::time)
    }
}

/// "2023-11-14 22:13 UTC". An app writes the moment in the person's time zone.
fn moment(at: &SystemTime) -> String {
    let full = crate::browser_session::render_rfc3339_millis(*at);
    let (day, time) = full.split_once('T').unwrap_or((&full, ""));
    format!("{day} {} UTC", time.get(..5).unwrap_or(time))
}

impl PhraseValue for u64 {
    fn spec(name: &'static str) -> ValueSpec {
        ValueSpec::new(name, ValueType::Count)
    }
    fn sent(&self) -> Option<SentValue> {
        Some(SentValue::count(*self))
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

choice! {
    /// Whether the login for a site can be copied from one of the person's browsers.
    BrowserLogin {
        Available = "available",
        OtherKeychain = "other_keychain",
        Temporary = "temporary",
        NothingSaved = "nothing_saved",
        ProtectedBySystem = "protected_by_system",
        Unreadable = "unreadable",
        Safari = "safari",
        NotCopyable = "not_copyable",
    }
}

choice! {
    /// Whether a running program uses the profile of the Fonso browser.
    ProgramCheck {
        NoneUsesIt = "none_uses_it",
        OneUsesIt = "one_uses_it",
        NotAllChecked = "not_all_checked",
    }
}

choice! {
    /// What the lock file in the profile of the Fonso browser says.
    LockCheck {
        Gone = "gone",
        ClosedProgram = "closed_program",
        OtherProgram = "other_program",
        RunningBrowser = "running_browser",
        OtherComputer = "other_computer",
        Unreadable = "unreadable",
    }
}

choice! {
    /// In which browser a Fonso wants to use a website.
    WhichBrowser {
        Own = "own",
        Yours = "yours",
    }
}

choice! {
    /// What a Fonso may do on a website.
    SiteAccess {
        Browse = "browse",
        Edit = "edit",
        Full = "full",
    }
}

impl SiteAccess {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Browse => "Browse",
            Self::Edit => "Edit",
            Self::Full => "Full site access",
        }
    }

    fn covers(self) -> &'static str {
        match self {
            Self::Browse => "Read pages and click ordinary links and buttons.",
            Self::Edit => "Browse, type and change form fields.",
            Self::Full => "Read, click, fill in forms and make lasting changes. This includes saving, sending, posting and submitting sign-in forms, payment forms and forms the browser can't fully check.",
        }
    }
}

choice! {
    /// Whether a card gives a Fonso its first access to a site or more than it has.
    AccessStep {
        New = "new",
        Increase = "increase",
        Switch = "switch",
    }
}

choice! {
    /// What the answers for all public sites allow there, if the card has any.
    PublicAccess {
        None = "none",
        Browse = "browse",
        Edit = "edit",
    }
}

choice! {
    /// Where a lasting answer counts.
    Where {
        Unsaid = "unsaid",
        ThisComputer = "this_computer",
    }
}

impl Where {
    /// What the English of a button ends with.
    pub(crate) fn suffix(self) -> &'static str {
        match self {
            Self::Unsaid => "",
            Self::ThisComputer => " on this computer",
        }
    }
}

fn website_question(
    browser: &WhichBrowser,
    access: &SiteAccess,
    step: &AccessStep,
    public: &PublicAccess,
) -> String {
    let browser = match browser {
        WhichBrowser::Own => "Fonso's own browser",
        WhichBrowser::Yours => "Your Chrome",
    };
    let name = access.name();
    let mut question = match (step, access) {
        (AccessStep::New, SiteAccess::Full) => format!("{browser}: allow {name}"),
        (AccessStep::New, _) => format!("{browser}: allow {name} access"),
        (AccessStep::Increase, _) => format!("{browser}: increase access to {name}"),
        (AccessStep::Switch, _) => format!("{browser}: switch to {name}"),
    };
    let public = match public {
        PublicAccess::None => None,
        PublicAccess::Browse => Some(SiteAccess::Browse),
        PublicAccess::Edit => Some(SiteAccess::Edit),
    };
    if public.is_some() {
        question.push_str(" on the listed sites");
    }
    if *access == SiteAccess::Full {
        question.push_str(", including sign-in and payment forms");
    }
    if let Some(public) = public {
        question.push_str(&format!(", or {} on eligible public sites", public.name()));
    }
    question + "?"
}

/// "a.com and b.org and their subdomains, and on c.net". The sites with their subdomains
/// always come first, because an app has the two lists and not the order between them.
fn lasting_sites(domains: Option<&Names>, sites: Option<&Names>) -> String {
    let domains = domains.map(|domains| match domains.0.len() {
        1 => format!("{domains} and its subdomains"),
        _ => format!("{domains} and their subdomains"),
    });
    let sites = sites.map(Names::to_string);
    let named: Vec<_> = domains.into_iter().chain(sites).collect();
    named.join(", and on ")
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
                        [$($((wire_name(stringify!($value)), $value.sent()),)+)?],
                    ),)+
                }
            }
        }

        /// The phrases as the published list has them.
        pub(crate) fn definitions() -> Vec<PhraseDefinition> {
            vec![$(
                PhraseDefinition::new($code, As::$place, $about)
                    $(.with_values([$(<$kind as PhraseValue>::spec(wire_name(stringify!($value))),)+]))?,
            )+]
        }

        /// The names in the code, in the order of the list.
        #[cfg(test)]
        const NAMES: &[&str] = &[$(stringify!($name),)+];
    };
}

/// A value named like a word of Rust, such as `where`, is written `r#where` there.
fn wire_name(name: &'static str) -> &'static str {
    name.trim_start_matches("r#")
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
    ABrowserOnThisComputer = "a_browser_on_this_computer", SENTENCE,
        "Where a login is copied from: one of the browsers of the person, never another computer.":
        "A browser on this computer.",
    AccessOnListedSites { access: SiteAccess } = "access_on_listed_sites", LABEL,
        "In front of what this kind of access allows on the sites that the card names.":
        format!("{} on the listed sites", access.name()),
    AccessOnPublicSites { access: SiteAccess } = "access_on_public_sites", LABEL,
        "In front of what this kind of access allows on every public site, if the person picks that answer.":
        format!("{} on eligible public sites", access.name()),
    Accessibility = "accessibility", LABEL,
        "Linux only: in front of the sentence that a yes also switches on the accessibility support of the desktop.":
        "Accessibility",
    Account = "account", LABEL,
        "In front of the account that a login belongs to, such as \"work\".":
        "Account",
    Allow = "allow", BUTTON,
        "The answer that allows what the card asks, on a card with one such answer.":
        "Allow",
    AllowAccessInYourChrome = "allow_access_in_your_chrome", TITLE,
        "The title of the card that asks what a Fonso may do on a website in the person's own Chrome.":
        "Allow access in your Chrome",
    AllowAppControl = "allow_app_control", TITLE,
        "The title of the card that asks whether a Fonso may use an app.":
        "Allow app control",
    AllowBrowserAccess = "allow_browser_access", TITLE,
        "The title of the card that asks what a Fonso may do on a website with its own browser.":
        "Allow browser access",
    AllowInAppForAWhile { app: Name, time: Duration } = "allow_in_app_for_a_while", BUTTON,
        "The answer that lets a Fonso use the mouse in this app for the given time.":
        format!("Allow in {app} for {}", minutes(time)),
    AllowMouseAndKeyboard = "allow_mouse_and_keyboard", TITLE,
        "The title of the card that asks whether a Fonso may move the real pointer and type into any app.":
        "Allow mouse and keyboard control",
    AllowMouseInApp { app: Name, time: Duration } = "allow_mouse_in_app", TITLE,
        "The title of the card that asks whether a Fonso may use the mouse in one app for the given time.":
        format!("Allow mouse control in {app} for {}", minutes(time)),
    AllowOnListedSitesForAWhile { time: Duration } = "allow_on_listed_sites_for_a_while", BUTTON,
        "The answer that allows the access for at most the given time, if the names of the sites are too long for a button. They stand below it.":
        format!("Allow for up to {} on the sites listed below", minutes(time)),
    AllowOnPublicSitesForAWhile { time: Duration } = "allow_on_public_sites_for_a_while", BUTTON,
        "The answer that allows the access on every public site for at most the given time.":
        format!("Allow on eligible public sites for up to {}", minutes(time)),
    AllowOnSitesForAWhile { sites: Names, time: Duration } = "allow_on_sites_for_a_while", BUTTON,
        "The answer that allows the access on these sites for at most the given time.":
        format!("Allow on {sites} for up to {}", minutes(time)),
    AllowThisCallOnce = "allow_this_call_once", BUTTON,
        "The answer that lets a Fonso use the app for this one step only.":
        "Allow this call once",
    AllowThisTakeoverOnce = "allow_this_takeover_once", BUTTON,
        "The answer that lets a Fonso use the mouse and keyboard for this one step only.":
        "Allow this takeover once",
    AllowUntilAppCloses = "allow_until_app_closes", BUTTON,
        "The answer that lets a Fonso use the app that is running now. Once that app has closed, the Fonso has to ask again.":
        "Allow until the app closes",
    AlwaysAllowApp { app: Name } = "always_allow_app", BUTTON,
        "The answer that lets a Fonso use this app until the person takes it back.":
        format!("Always allow {app}"),
    AlwaysAllowComputer = "always_allow_computer", BUTTON,
        "The answer that lets a Fonso use every app but terminals, the mouse and the keyboard until the person takes it back.":
        "Always allow the whole computer",
    AlwaysAllowOnListedSites { r#where: Where } = "always_allow_on_listed_sites", BUTTON,
        "The answer that allows the access until the person takes it back, if the names of the sites are too long for a button. They stand below it.":
        format!("Always allow on the sites listed below{}", r#where.suffix()),
    AlwaysAllowOnPublicSites { r#where: Where } = "always_allow_on_public_sites", BUTTON,
        "The answer that allows the access on every public site until the person takes it back.":
        format!("Always allow on eligible public sites{}", r#where.suffix()),
    AlwaysAllowOnSites { sites: Option<Names>, domains: Option<Names>, r#where: Where } = "always_allow_on_sites", BUTTON,
        "The answer that allows the access until the person takes it back. \"domains\" are sites that include their subdomains, \"sites\" only count exactly. At least one of the two is there. \"where\" is \"this_computer\" if it counts on this one only although the person has others.":
        format!("Always allow on {}{}", lasting_sites(domains.as_ref(), sites.as_ref()), r#where.suffix()),
    App = "app", LABEL,
        "In front of what identifies an app on this computer, such as com.example.Editor or a path.":
        "App",
    ApplicationChanged = "application_changed", LABEL,
        "In front of the warning that an app is no longer signed as it was when the person approved it.":
        "Application changed",
    AskForApp { app: Name } = "ask_for_app", SENTENCE,
        "The question on the card that asks whether a Fonso may use this app.":
        format!("Allow access to {app}?"),
    AskForMouseAndKeyboard = "ask_for_mouse_and_keyboard", SENTENCE,
        "The question on the card that asks whether a Fonso may move the real pointer and type into any app.":
        "Allow control of your mouse and keyboard?",
    AskForMouseInApp { app: Name, time: Duration } = "ask_for_mouse_in_app", SENTENCE,
        "The question on the card that asks whether a Fonso may use the mouse in one app for the given time.":
        format!("Allow use of your mouse in {app} for {}?", minutes(time)),
    AskForWebsiteAccess { browser: WhichBrowser, access: SiteAccess, step: AccessStep, public: PublicAccess } = "ask_for_website_access", SENTENCE,
        "The question on the card of a website. \"browser\" is the one of the Fonso or the person's own Chrome. \"step\" is \"increase\" or \"switch\" if the Fonso can already read the site. \"public\" is what an answer for all public sites allows there, and with \"none\" the card has no such answer. \"full\" includes signing in and paying.":
        website_question(browser, access, step, public),
    AskToClearTheRecord = "ask_to_clear_the_record", SENTENCE,
        "The question whether to forget that the last Fonso browser may still be running, so that a new one can open.":
        "Clear the stuck record so the Fonso browser can open again?",
    AskToCopyLogin { site: Name } = "ask_to_copy_login", SENTENCE,
        "The question on the card that asks whether the login for this site is copied from the person's browser.":
        format!("Copy your {site} login into the Fonso browser?"),
    AskToSaveLogin { site: Name } = "ask_to_save_login", SENTENCE,
        "The question on the card before the person signs in to a site in a new window, so that Fonsos can use that login later.":
        format!("Save your {site} login in the Credential Vault?"),
    AskToUseProfilesHere = "ask_to_use_profiles_here", SENTENCE,
        "The question on the card for when the folder of the Fonso browser was moved or restored.":
        "Use the Fonso browser profiles at their new location?",
    BeforeClearing = "before_clearing", LABEL,
        "In front of what still happens after a yes, before the record is cleared.":
        "Before clearing",
    Browser = "browser", LABEL,
        "In front of the browser that the card is about.":
        "Browser",
    BrowserChecks { programs: ProgramCheck, lock: LockCheck } = "browser_checks", SENTENCE,
        "What was found when it was checked whether the last Fonso browser still runs: first in the running programs, then in the lock file that a browser keeps while it runs.":
        format!(
            "{}; {}",
            match programs {
                ProgramCheck::NoneUsesIt => "No running program is using the Fonso browser profile",
                ProgramCheck::OneUsesIt => "A running program is using the Fonso browser profile",
                ProgramCheck::NotAllChecked => "The running programs could not all be checked",
            },
            match lock {
                LockCheck::Gone => "The browser's lock file is gone",
                LockCheck::ClosedProgram => "The browser's lock points to a program that has closed",
                LockCheck::OtherProgram => "The browser's lock points to a program that isn't a browser",
                LockCheck::RunningBrowser => "The browser's lock points to a running browser",
                LockCheck::OtherComputer => "The browser's lock was created on another computer",
                LockCheck::Unreadable => "The browser's lock could not be read",
            }
        ),
    BrowserLaunched = "browser_launched", LABEL,
        "In front of the time at which the last Fonso browser was started.":
        "Browser launched",
    BrowserProfilesMoved = "browser_profiles_moved", TITLE,
        "The title of the card for when the folder of the Fonso browser was moved or restored.":
        "Browser profiles moved",
    BrowserState { state: BrowserLogin } = "browser_state", VALUE,
        "Beside the name of one of the person's browsers: whether the login for the site can be copied from it, and if not, why.":
        match state {
            BrowserLogin::Available => "login available",
            BrowserLogin::OtherKeychain => "can't be copied (different keychain)",
            BrowserLogin::Temporary => "only a temporary login is saved",
            BrowserLogin::NothingSaved => "nothing saved",
            BrowserLogin::ProtectedBySystem => "The operating system protects this browser's data",
            BrowserLogin::Unreadable => "can't read saved logins",
            BrowserLogin::Safari => "can't be copied from Safari",
            BrowserLogin::NotCopyable => "can't be copied",
        },
    Checked = "checked", LABEL,
        "In front of what was found when it was checked whether the last Fonso browser still runs.":
        "Checked",
    ChecksRunAgain = "checks_run_again", SENTENCE,
        "After a yes it's checked once more whether the last Fonso browser still runs. If it does, nothing is cleared.":
        "These checks run again.",
    ClearIt = "clear_it", BUTTON,
        "The answer that forgets the last Fonso browser, so that a new one can open.":
        "Clear it",
    Commands = "commands", LABEL,
        "In front of the sentence that a Fonso can run commands in a terminal.":
        "Commands",
    CopyALogin = "copy_a_login", TITLE,
        "The title of the card that asks whether a login is copied from the person's browser into the one of the Fonso.":
        "Copy a login",
    CopyLoginFrom { browser: Name } = "copy_login_from", BUTTON,
        "The answer that copies the login from this browser of the person.":
        format!("Copy my login from {browser}"),
    Covers = "covers", LABEL,
        "In front of what the person allows with this card.":
        "Covers",
    CoversEveryApp = "covers_every_app", SENTENCE,
        "Below the answer that allows the whole computer for a while.":
        "Covers every app, including taking over your mouse and keyboard.",
    CoversEveryAppButTerminals = "covers_every_app_but_terminals", SENTENCE,
        "Below the answer that allows the whole computer for good.":
        "Covers every app except terminals, including taking over your mouse and keyboard.",
    DifferentAppsRunInIt = "different_apps_run_in_it", SENTENCE,
        "Below the answer for a program such as Python or Java, because a yes for it covers each app that runs in it.":
        "Different apps can run in this program",
    DomainsAre { domains: Names } = "domains_are", SENTENCE,
        "Below an answer whose button has no room for them: the sites that include their subdomains.":
        format!("Sites with their subdomains: {domains}"),
    DontAllow = "dont_allow", BUTTON,
        "The answer that turns down what the card asks.":
        "Don't allow",
    EndsEarlyAfterARestart = "ends_early_after_a_restart", SENTENCE,
        "Below an answer for a while: it ends before its time if this part of CortexKit restarts.":
        "Ends early if Browser and Computer Use restarts.",
    FixTheFonsoBrowser = "fix_the_fonso_browser", TITLE,
        "The title of the card for when the Fonso browser doesn't open, because it may still be running since before a restart.":
        "Fix the Fonso browser",
    From = "from", LABEL,
        "In front of where the login is copied from.":
        "From",
    FrontAndPointerInAnyApp = "front_and_pointer_in_any_app", SENTENCE,
        "What the person allows on the card about their mouse and keyboard.":
        "Bringing apps to the front, typing into them and moving your real pointer, in any app on the screen.",
    ISignInMyself = "i_sign_in_myself", BUTTON,
        "The answer that copies nothing: the person signs in to the site in the Fonso browser.":
        "I'll sign in myself",
    InANewEmptyWindow { system: CaptureSystem } = "in_a_new_empty_window", SENTENCE,
        "Where the person signs in when a login is saved. The word \"windows\" adds that on Windows the temporary folder of the sign-in can get into backups.":
        match system {
            CaptureSystem::Any => "Sign in in a new, empty browser window; your own browser is not touched",
            CaptureSystem::Windows => "Sign in in a new, empty browser window; your own browser is not touched. On Windows, the temporary sign-in folder isn't excluded from backup programs other than Windows' own, for the few minutes it exists.",
        },
    InYourLoginStore = "in_your_login_store", SENTENCE,
        "Where a saved login is kept: in the Credential Vault on this computer.":
        "Your CortexKit login store.",
    KeepItLocked = "keep_it_locked", BUTTON,
        "The answer that changes nothing, so the Fonso browser stays closed.":
        "Keep it locked",
    KeepsProfiles { count: u64 } = "keeps_profiles", SENTENCE,
        "Windows only: below the question whether the moved folder is used, how many Fonsos keep their browser with its sign-ins.":
        match count {
            1 => "Keeps 1 browser profile.".to_owned(),
            count => format!("Keeps {count} browser profiles."),
        },
    LastBrowserNotConfirmedClosed = "last_browser_not_confirmed_closed", SENTENCE,
        "The reason why the Fonso browser doesn't open.":
        "After a restart, CortexKit couldn't confirm the last Fonso browser had closed.",
    LaunchedAt { at: SystemTime } = "launched_at", VALUE,
        "When the last Fonso browser was started. The English has the time in UTC.":
        moment(at),
    Limit = "limit", LABEL,
        "In front of what an answer doesn't change.":
        "Limit",
    Location = "location", LABEL,
        "In front of the path of the folder where the Fonso browser is now.":
        "Location",
    MaySignYouOutElsewhere = "may_sign_you_out_elsewhere", SENTENCE,
        "What saving a login can do to the person's other browsers.":
        "Some sites allow one sign-in at a time; signing in here may sign you out of this site in your other browsers.",
    MouseInAppCovers { app: Name, time: Duration } = "mouse_in_app_covers", SENTENCE,
        "What the person allows on the card about the mouse in one app for the given time.":
        format!(
            "This covers the use of your mouse in {app} for the next {}. {app} may come to the front during that time.",
            minutes(time)
        ),
    NamedAccessCovers { access: SiteAccess } = "named_access_covers", SENTENCE,
        "Below an answer: the kind of access, and what a Fonso can do with it.":
        format!("{}: {}", access.name(), access.covers()),
    NoCookieIsRead = "no_cookie_is_read", SENTENCE,
        "What the person can rely on when a login is copied. A login is kept in cookies.":
        "No cookie value is read by any Fonso or worker",
    NumberOfProfiles { count: u64 } = "number_of_profiles", VALUE,
        "How many Fonsos have their browser in the moved folder. The number stands alone.":
        count.to_string(),
    OnlyFonsoProfiles = "only_fonso_profiles", SENTENCE,
        "The answer changes nothing about the person's own browsers.":
        "Only Fonso browser profiles are affected.",
    OnlyOverHttps = "only_over_https", SENTENCE,
        "Below a lasting answer for sites with their subdomains: which addresses count.":
        "Only over HTTPS on the standard port (443).",
    OpenedAfterSignIn = "opened_after_sign_in", LABEL,
        "In front of the page that is opened as the person once they have signed in, to see whether the login works.":
        "Opened after sign-in",
    OtherBrowsers = "other_browsers", LABEL,
        "In front of what saving a login can do to the person's other browsers.":
        "Other browsers",
    OtherProgramsCanChangeIt = "other_programs_can_change_it", SENTENCE,
        "Windows only: below an answer that counts until the app closes, as the reason why it can't count for longer.":
        "Other programs can change this app's files",
    Privacy = "privacy", LABEL,
        "In front of the sentence that no Fonso reads the login that is copied.":
        "Privacy",
    ProfilesAffected = "profiles_affected", LABEL,
        "In front of the number of Fonsos whose browser is in the moved folder.":
        "Profiles affected",
    PublicSitesAskAgain = "public_sites_ask_again", SENTENCE,
        "What the answer for all public sites leaves out. For that the person gets another card.":
        "The Fonso needs separate approval for actions the browser recognizes as saving, sending, posting or submitting forms.",
    Publisher = "publisher", LABEL,
        "In front of the name of the company that signed an app.":
        "Publisher",
    ReadingAndActingInApp = "reading_and_acting_in_app", SENTENCE,
        "What the person allows on the card of an app.":
        "Reading and acting inside this app.",
    SaveALogin = "save_a_login", TITLE,
        "The title of the card before the person signs in to a site so that the login can be saved.":
        "Save a login",
    ShowsYourOwnNetwork = "shows_your_own_network", SENTENCE,
        "A page on the internet also shows something from the person's own network, such as the page of a router.":
        "This page also shows content from your own network. If you allow it, the Fonso sees that, too.",
    SignInPage = "sign_in_page", LABEL,
        "In front of the address where the person will type their password.":
        "Sign-in page",
    SignatureHasChanged = "signature_has_changed", SENTENCE,
        "The warning that an app is no longer signed as it was when the person approved it, so somebody could have replaced it.":
        "This application's code signature has changed since it was approved, so it may not be the application you approved",
    Site = "site", LABEL,
        "In front of the address of the website on the card about the person's own Chrome.":
        "Site",
    SiteCanSaveByItself = "site_can_save_by_itself", SENTENCE,
        "The limit binds the Fonso and not the website: a site can save something as soon as somebody types.":
        "A site can save changes when the Fonso clicks or types. These limits apply to the Fonso's actions, not to how the site responds.",
    SitesAre { sites: Names } = "sites_are", SENTENCE,
        "Below an answer whose button has no room for them: the sites that only count exactly.":
        format!("Sites: {sites}"),
    Storage = "storage", LABEL,
        "In front of the place where a saved login is kept.":
        "Storage",
    SubdomainsOnlyOverHttps = "subdomains_only_over_https", SENTENCE,
        "The same if the answer also names sites without their subdomains, for which it does not hold.":
        "Entries that include subdomains: only over HTTPS on the standard port (443).",
    SwitchesAccessibilityOn = "switches_accessibility_on", SENTENCE,
        "Linux only: a yes also changes this setting of the desktop, because apps can't be read without it.":
        "This also switches on your desktop's accessibility support, so that Fonsos can see your apps.",
    TerminalRunsCommands { fonso: Option<Fonso> } = "terminal_runs_commands", SENTENCE,
        "What using a terminal means, on the card of a terminal and of the whole computer. Without a name it's any Fonso.":
        format!(
            "In a terminal, {} can run any command as you.",
            fonso.as_ref().map_or("a Fonso", |fonso| &fonso.name)
        ),
    TheFonsoBrowserProfile = "the_fonso_browser_profile", VALUE,
        "What the card is about, shown where another card has the name of an app.":
        "the Fonso browser profile",
    TheFonsoBrowserProfiles = "the_fonso_browser_profiles", VALUE,
        "What the card is about, shown where another card has the name of an app.":
        "the Fonso browser profiles",
    TheseSites { sites: Names } = "these_sites", VALUE,
        "What the card is about if it asks for several sites. The names stand alone.":
        sites.to_string(),
    TimeNotRecorded = "time_not_recorded", VALUE,
        "If it isn't known when the last Fonso browser was started.":
        "Time not recorded",
    ToStop = "to_stop", LABEL,
        "In front of how the person stops a Fonso that moves the pointer or types.":
        "To stop",
    TouchMouseOrKeyboard = "touch_mouse_or_keyboard", SENTENCE,
        "How the person stops a Fonso that moves the pointer or types.":
        "Touch your mouse or keyboard.",
    Unknown = "unknown", VALUE,
        "Beside Publisher or App, if the computer can't tell who published an app or which one it is.":
        "unknown",
    UseAppForAWhile { app: Name, time: Duration } = "use_app_for_a_while", BUTTON,
        "The answer that lets a Fonso use this app for the given time.":
        format!("Use {app} for {}", minutes(time)),
    UseComputerForAWhile { time: Duration } = "use_computer_for_a_while", BUTTON,
        "The answer that lets a Fonso use every app, the mouse and the keyboard for the given time.":
        format!("Use the whole computer for {}", minutes(time)),
    UseThemHere = "use_them_here", BUTTON,
        "The answer that says that the moved folder of the Fonso browser is the right one.":
        "Use them here",
    Warning = "warning", LABEL,
        "In front of what the person should know before they allow a website.":
        "Warning",
    WhatAccessCovers { access: SiteAccess } = "what_access_covers", SENTENCE,
        "What a Fonso can do on a website with this kind of access.":
        access.covers(),
    Why = "why", LABEL,
        "In front of the reason why the Fonso browser doesn't open.":
        "Why",
    YourMouseAndKeyboard = "your_mouse_and_keyboard", VALUE,
        "What the card is about, shown where another card has the name of an app.":
        "your mouse and keyboard",
    YourOwnChrome = "your_own_chrome", VALUE,
        "Beside Browser: the person's own Chrome, where they are signed in to their sites.":
        "Your own Chrome, signed in as you",
    YourOwnNetwork = "your_own_network", LABEL,
        "In front of the sentence that a page also shows something from the person's own network.":
        "Your own network",
}

#[cfg(test)]
mod tests;
