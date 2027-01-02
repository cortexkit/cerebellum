//! What a card or permission row says: the English, and the facts from which an app makes the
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

use cerebellum_ability::label::{clean_app_name, ANOTHER_MAIL_ACCOUNT, UNNAMED_APP};
use cortexkit_causes::{
    As, Join, Phrase as SentPhrase, PhraseDefinition, Text, ThingOf, Value as SentValue, ValueSpec,
    ValueType,
};
use serde::{Serialize, Serializer};
use serde_json::{Map, Value};

use super::ConsentCard;
use cerebellum_ability::changes::Operation;

mod approval;
mod organizer;
pub use organizer::{ListedChange, StandingChange};

/// What a yes for a whole mail account covers.
pub(crate) const EVERY_MAILBOX: &str = "all mailboxes except Junk, Spam and Trash";

/// The largest `words` that Approvals takes, as JSON.
const MAX_WORDS_BYTES: usize = 262_144;

/// One text on a card or permission row. It serializes as its English.
#[derive(Clone, Debug, PartialEq)]
pub struct Said {
    english: String,
    /// What `english` says, as phrases with their values. Approvals gets it in `words`.
    words: Text,
}

impl Said {
    /// A text that isn't ours and is shown as it is: a name, an address, an account.
    /// Never one of our own sentences, because nobody would translate it.
    pub fn as_written(text: impl Into<String>) -> Self {
        Self {
            english: text.into(),
            words: Text::AsWritten,
        }
    }

    /// What stands where a card has the name of an app.
    pub(crate) fn app(name: &str) -> Self {
        match Name::of_app(name) {
            Some(name) => Self::as_written(name.0),
            None => Phrase::AnAppWithoutAReadableName.into(),
        }
    }

    /// Several sentences one after the other.
    pub fn sentences(parts: impl IntoIterator<Item = Self>) -> Self {
        Self::joined(Join::SENTENCES, " ", parts)
    }

    /// Several texts, each on a line of its own.
    pub fn lines(parts: impl IntoIterator<Item = Self>) -> Self {
        Self::joined(Join::LINES, "\n", parts)
    }

    /// Several short texts in one line, such as an account and its mailbox.
    pub fn dots(parts: impl IntoIterator<Item = Self>) -> Self {
        Self::joined(Join::DOTS, " · ", parts)
    }

    fn joined(join: &str, between: &str, parts: impl IntoIterator<Item = Self>) -> Self {
        let mut parts: Vec<_> = parts.into_iter().collect();
        if parts.len() == 1 {
            return parts.remove(0);
        }
        let (english, words): (Vec<_>, _) = parts
            .into_iter()
            .map(|part| match part.words {
                // Inside a row, the text itself says what is shown as it is.
                Text::AsWritten => (part.english.clone(), Text::written(part.english)),
                words => (part.english, words),
            })
            .unzip();
        Self {
            english: english.join(between),
            words: Text::joined(join, words),
        }
    }

    pub fn english(&self) -> &str {
        &self.english
    }

    /// The facts as they are sent, or `None` if they can't be, because a row has more than
    /// 32 parts or a value is longer than one can be.
    pub fn sent(&self) -> Option<Value> {
        self.words.check().ok()?;
        serde_json::to_value(&self.words).ok()
    }
}

impl From<Phrase> for Said {
    fn from(phrase: Phrase) -> Self {
        Self {
            english: phrase.english(),
            words: Text::Phrase(phrase.sent()),
        }
    }
}

impl Serialize for Said {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.english)
    }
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

/// The texts of one choice or one row, by the member that holds them.
pub type Members<'a> = Vec<(&'static str, &'a Said)>;

/// Every text that stands on a card. A card that isn't a [`ConsentCard`] names its texts
/// here, too, so that all cards send their facts in the same form.
pub struct Texts<'a> {
    pub title: &'a Said,
    pub prompt: &'a Said,
    pub target: &'a Said,
    pub facts: &'a [super::Fact],
    /// By the id of the choice, with the decline.
    pub options: Vec<(&'a str, Members<'a>)>,
    /// The label of a preview that Approvals doesn't keep.
    pub transient_preview: Option<&'a Said>,
    /// Phrases already present in the preview, in the order they appear there.
    pub preview_notes: &'a [Phrase],
    pub picks: Vec<Section<'a>>,
}

/// The texts of one list to pick from.
pub struct Section<'a> {
    pub(crate) key: &'a str,
    pub(crate) label: &'a Said,
    pub(crate) item_noun: &'a Said,
    /// By the id of the row.
    pub(crate) rows: Vec<(&'a str, Members<'a>)>,
}

impl Texts<'_> {
    /// The facts of all these texts, under the names that Approvals gives them, or `None`
    /// if one of them can't be sent or they're too many.
    pub fn words(&self) -> Option<Value> {
        let by_id = |texts: &[(&str, Members<'_>)]| {
            let object = |(id, members): &(&str, Members<'_>)| {
                Some((
                    (*id).to_owned(),
                    Value::Object(entries(members.iter().copied())?),
                ))
            };
            texts
                .iter()
                .map(object)
                .collect::<Option<Map<_, _>>>()
                .map(Value::Object)
        };
        let mut words = entries([("title", self.title), ("prompt", self.prompt)])?;
        let target = entries([("label", self.target)])?;
        words.insert("target".into(), Value::Object(target));
        if !self.facts.is_empty() {
            let facts = self.facts.iter().map(of_fact).collect::<Option<_>>()?;
            words.insert("facts".into(), Value::Array(facts));
        }
        words.insert("options".into(), by_id(&self.options)?);
        if let Some(label) = self.transient_preview {
            let preview = entries([("label", label)])?;
            words.insert("transient_preview".into(), Value::Object(preview));
        }
        if !self.preview_notes.is_empty() {
            if self.transient_preview.is_none() || self.preview_notes.len() > 8 {
                return None;
            }
            let notes = self
                .preview_notes
                .iter()
                .cloned()
                .map(|phrase| Said::from(phrase).sent())
                .collect::<Option<_>>()?;
            words.insert("preview_notes".into(), Value::Array(notes));
        }
        if !self.picks.is_empty() {
            let mut picks = Map::new();
            for section in &self.picks {
                let texts = [("label", section.label), ("item_noun", section.item_noun)];
                let mut texts = entries(texts)?;
                texts.insert("rows".into(), by_id(&section.rows)?);
                picks.insert(section.key.to_owned(), Value::Object(texts));
            }
            words.insert("picks".into(), Value::Object(picks));
        }
        fitting(Value::Object(words))
    }
}

pub(super) fn of_card(card: &ConsentCard) -> Option<Value> {
    let mut options = Vec::new();
    for option in &card.grants {
        let mut texts = vec![("label", &option.label)];
        texts.extend(option.detail.iter().map(|text| ("detail", text)));
        texts.extend(option.local_label.iter().map(|text| ("local_label", text)));
        options.push((option.id.as_str(), texts));
    }
    options.push((&card.decline.id, vec![("label", &card.decline.label)]));
    Texts {
        title: &card.title,
        prompt: &card.prompt,
        target: &card.target.label,
        facts: &card.facts,
        options,
        transient_preview: None,
        preview_notes: &[],
        picks: Vec::new(),
    }
    .words()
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
pub struct Name(String);

impl Name {
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// `None` for an app without any readable name. The words that stand for it are ours,
    /// so they are part of the phrase and not a name.
    pub fn of_app(name: &str) -> Option<Self> {
        (name != UNNAMED_APP).then(|| Self::new(name))
    }
}

fn app_name(app: &Option<Name>) -> &str {
    app.as_ref().map_or(UNNAMED_APP, |name| &name.0)
}

/// "Another account 2 (ada@example.com)". An account without a readable name has a number
/// if there are several of them.
fn mail_account(account: Option<&Name>, address: Option<&Name>, number: Option<u64>) -> String {
    let mut shown = match (account, number) {
        (Some(account), _) => account.to_string(),
        (None, Some(number)) => format!("{ANOTHER_MAIL_ACCOUNT} {number}"),
        (None, None) => ANOTHER_MAIL_ACCOUNT.to_owned(),
    };
    if let Some(address) = address {
        shown.push_str(&format!(" ({address})"));
    }
    shown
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
pub struct Names(Vec<String>);

impl Names {
    /// `None` for no names at all.
    pub(crate) fn any(names: Vec<String>) -> Option<Self> {
        (!names.is_empty()).then_some(Self(names))
    }
}

/// "a", "a and b" or "a, b and c".
impl fmt::Display for Names {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        and_list(&self.0, f)
    }
}

fn and_list<T: std::borrow::Borrow<str>>(items: &[T], f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match items {
        [] => Ok(()),
        [only] => f.write_str(only.borrow()),
        [head @ .., last] => write!(f, "{} and {}", head.join(", "), last.borrow()),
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
pub struct Fonso {
    pub(crate) id: String,
    pub(crate) name: String,
}

impl Fonso {
    /// The Fonso with its name as it can stand in a sentence. `None` if nothing of the
    /// name can be shown.
    pub fn named(id: &str, name: &str) -> Option<Self> {
        Some(Self {
            id: id.into(),
            name: clean_app_name(name)?,
        })
    }
}

impl PhraseValue for Fonso {
    fn spec(name: &'static str) -> ValueSpec {
        ValueSpec::thing(name, ThingOf::FONSO)
    }
    fn sent(&self) -> Option<SentValue> {
        Some(SentValue::thing_named(&self.id, &self.name))
    }
}

/// An ability by the name of its package, with its title. An app has its own names for the
/// built-in ones.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ability {
    pub(crate) id: String,
    pub(crate) title: String,
}

impl Ability {
    /// A package id and its already prepared display title.
    pub fn titled(id: &str, title: &str) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
        }
    }
}

impl fmt::Display for Ability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.title)
    }
}

impl PhraseValue for Ability {
    fn spec(name: &'static str) -> ValueSpec {
        ValueSpec::thing(name, ThingOf::PLUGIN)
    }
    fn sent(&self) -> Option<SentValue> {
        Some(SentValue::thing_named(&self.id, &self.title))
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

/// "14 Nov 2023, 22:13 UTC". An app writes the moment in the person's time zone.
fn moment(at: &SystemTime) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let full = cerebellum_core::wall_time::render_rfc3339_millis(*at);
    let written = || {
        let (day, time) = full.split_once('T')?;
        let mut parts = day.split('-');
        let year = parts.next()?;
        let month = parts.next()?.parse::<usize>().ok()?;
        let month = MONTHS.get(month.checked_sub(1)?)?;
        let day = parts.next()?.trim_start_matches('0');
        Some(format!("{day} {month} {year}, {} UTC", time.get(..5)?))
    };
    written().unwrap_or(full.clone())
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
        pub enum $name {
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
    /// What kind of organizer item the preview talks about.
    ChangeItem {
        Reminder = "reminder",
        Event = "event",
        Contact = "contact",
        Note = "note",
    }
}

choice! {
    /// The items whose before and after values can be identical in the preview.
    UnchangedItem {
        Reminder = "reminder",
        Event = "event",
        Contact = "contact",
    }
}

choice! {
    /// How Permissions names the place covered by a saved change approval.
    ChangePlace {
        List = "list",
        Calendar = "calendar",
        Contacts = "contacts",
        Folder = "folder",
    }
}

impl ChangeItem {
    pub fn noun(self) -> &'static str {
        match self {
            Self::Reminder => "reminder",
            Self::Event => "event",
            Self::Contact => "contact",
            Self::Note => "note",
        }
    }
}

impl From<UnchangedItem> for ChangeItem {
    fn from(item: UnchangedItem) -> Self {
        match item {
            UnchangedItem::Reminder => Self::Reminder,
            UnchangedItem::Event => Self::Event,
            UnchangedItem::Contact => Self::Contact,
        }
    }
}

impl ChangePlace {
    fn label(self) -> &'static str {
        match self {
            Self::List => "The list",
            Self::Calendar => "The calendar",
            Self::Contacts => "The contacts in",
            Self::Folder => "The folder",
        }
    }
}

choice! {
    /// Counted nouns already used to describe choices on ability cards.
    HistoryNoun {
        App = "noun_app",
        Calendar = "noun_calendar",
        Chat = "noun_chat",
        Command = "noun_command",
        ContactGroup = "noun_contact_group",
        MailCommand = "noun_mail_command",
        Mailbox = "noun_mailbox",
        NoteFolder = "noun_note_folder",
        ReminderList = "noun_reminder_list",
        Site = "noun_site",
    }
}

impl HistoryNoun {
    fn english(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Calendar => "calendar",
            Self::Chat => "chat",
            Self::Command => "command",
            Self::ContactGroup => "contact group",
            Self::MailCommand => "mail command",
            Self::Mailbox => "mailbox",
            Self::NoteFolder => "note folder",
            Self::ReminderList => "reminder list",
            Self::Site => "site",
        }
    }

    pub fn from_english(noun: &str) -> Option<Self> {
        [
            Self::App,
            Self::Calendar,
            Self::Chat,
            Self::Command,
            Self::ContactGroup,
            Self::MailCommand,
            Self::Mailbox,
            Self::NoteFolder,
            Self::ReminderList,
            Self::Site,
        ]
        .into_iter()
        .find(|choice| choice.english() == noun)
    }
}

pub fn counted_noun(noun: &str, count: u64) -> String {
    match count {
        1 => format!("1 {noun}"),
        _ if noun.ends_with(['x', 's']) => format!("{count} {noun}es"),
        _ => format!("{count} {noun}s"),
    }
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

choice! {
    /// Whether a sentence speaks about one site or several. It is a choice and not a
    /// number, because an app refuses a number that its sentence doesn't show.
    SiteCount {
        One = "one",
        Several = "several",
    }
}

choice! {
    /// What a listed permission allows, including partial access from older versions.
    PermissionAccess {
        Browse = "browse",
        Edit = "edit",
        Full = "full",
        ReadOnly = "read_only",
        Read = "read",
        ReadAndClick = "read_and_click",
        ReadAndType = "read_and_type",
        ReadAndChange = "read_and_change",
    }
}

impl PermissionAccess {
    fn name(self) -> &'static str {
        match self {
            Self::Browse => SiteAccess::Browse.name(),
            Self::Edit => SiteAccess::Edit.name(),
            Self::Full => SiteAccess::Full.name(),
            Self::ReadOnly => "Read only",
            Self::Read => "Read",
            Self::ReadAndClick => "Read and use ordinary links and buttons",
            Self::ReadAndType => "Read, type and change form fields",
            Self::ReadAndChange => "Read, fill in forms and make lasting changes",
        }
    }
}

choice! {
    /// Whether a website permission also covers the site's subdomains.
    SiteReach {
        Exact = "exact",
        WithSubdomains = "with_subdomains",
    }
}

impl WhichBrowser {
    fn in_permission(self) -> &'static str {
        match self {
            Self::Own => "the Fonso's own browser",
            Self::Yours => "your Chrome",
        }
    }
}

/// The types of form a permission may submit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    SignIn,
    Payment,
    Unchecked,
}

impl Form {
    fn word(self) -> &'static str {
        match self {
            Self::SignIn => "sign_in",
            Self::Payment => "payment",
            Self::Unchecked => "unchecked",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::SignIn => "sign-in forms",
            Self::Payment => "payment forms",
            Self::Unchecked => "forms the browser can't fully check",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Forms(Vec<Form>);

impl Forms {
    pub fn any(forms: Vec<Form>) -> Option<Self> {
        (!forms.is_empty()).then_some(Self(forms))
    }
}

impl fmt::Display for Forms {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<_> = self.0.iter().map(|form| form.name()).collect();
        and_list(&names, f)
    }
}

impl PhraseValue for Forms {
    fn spec(name: &'static str) -> ValueSpec {
        ValueSpec::choices(
            name,
            [Form::SignIn, Form::Payment, Form::Unchecked].map(Form::word),
        )
    }

    fn sent(&self) -> Option<SentValue> {
        Some(SentValue::choices(
            self.0.iter().map(|form| form.word()),
            self.0.len() as u64,
        ))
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
    /// What a Fonso that can already read a website may do there after a yes.
    MoreAccess {
        Edit = "edit",
        Full = "full",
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
            Self::ThisComputer => ", on this computer only",
        }
    }
}

/// The question of a website card: `asked`, and where the answers count.
fn website_question(
    browser: &WhichBrowser,
    asked: &str,
    full: bool,
    public: &PublicAccess,
) -> String {
    let browser = match browser {
        WhichBrowser::Own => "Fonso's own browser",
        WhichBrowser::Yours => "Your Chrome",
    };
    let public = match public {
        PublicAccess::None => None,
        PublicAccess::Browse => Some(SiteAccess::Browse),
        PublicAccess::Edit => Some(SiteAccess::Edit),
    };
    let mut question = format!("{browser}: {asked}");
    if public.is_some() {
        question.push_str(" on the sites named on this card");
    }
    if full {
        question.push_str(", including sign-in and payment forms");
    }
    if let Some(public) = public {
        question.push_str(&format!(", or {} on all public websites", public.name()));
    }
    question + "?"
}

/// "Always allow on a.com and b.org and their subdomains, and on c.net without subdomains".
/// The sites with their subdomains always come first, because an app has the two lists and
/// not the order between them. That an answer counts on this computer only stands in front,
/// so that it isn't read as a part of the last site.
fn always_on_sites(domains: Option<&Names>, sites: Option<&Names>, counts: Where) -> String {
    let domains = domains.map(|domains| match domains.0.len() {
        1 => format!("{domains} and its subdomains"),
        _ => format!("{domains} and their subdomains"),
    });
    let (start, on) = match counts {
        Where::Unsaid => ("Always allow on ", "on "),
        Where::ThisComputer => ("Always allow, on this computer only: ", ""),
    };
    match (domains, sites) {
        (Some(domains), Some(sites)) => {
            format!("{start}{domains}, and {on}{sites} without subdomains")
        }
        (Some(domains), None) => format!("{start}{domains}"),
        (None, Some(sites)) => format!("{start}{sites}, without subdomains"),
        (None, None) => format!("{start}these sites"),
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
        /// The texts of ours that can stand on a card or permission row.
        #[allow(dead_code, reason = "each operating system uses only some of them")]
        #[derive(Clone, Debug, PartialEq, Eq)]
        pub enum Phrase {
            $($name $({ $($value: $kind),+ })?,)+
        }

        impl Phrase {
            pub fn english(&self) -> String {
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
        pub(crate) const NAMES: &[&str] = &[$(stringify!($name),)+];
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
    AbilityAllChats { ability: Ability } = "ability_all_chats", LABEL,
        "On a permission history row: this ability's permission covers all chats, rather than a count of individual conversations.":
        format!("{ability}: {}", crate::ability_grants::card_text::ALL_CHATS),
    AbilityWithCount { ability: Ability, count: u64, noun: HistoryNoun } = "ability_with_count", LABEL,
        "On a permission history row: one kind of choice, with singular or plural for the noun according to its count, such as Calendar: 1 calendar or Calendar: 2 calendars.":
        format!("{ability}: {}", counted_noun(noun.english(), *count)),
    AbilityWithTwoCounts { ability: Ability, count: u64, noun: HistoryNoun, second_count: u64, second_noun: HistoryNoun } = "ability_with_two_counts", LABEL,
        "On a permission history row: two kinds of choice, with singular or plural for each noun according to its own count, such as Apple Mail: 1 mailbox and 2 mail commands.":
        format!("{ability}: {} and {}", counted_noun(noun.english(), *count), counted_noun(second_noun.english(), *second_count)),
    AccessOnListedSites { access: SiteAccess } = "access_on_listed_sites", LABEL,
        "In front of what this kind of access allows on the sites that the card names.":
        format!("{} on the sites named on this card", access.name()),
    AccessOnPublicSites { access: SiteAccess } = "access_on_public_sites", LABEL,
        "In front of what this kind of access allows on every public site, if the person picks that answer.":
        format!("{} on all public websites", access.name()),
    Accessibility = "accessibility", LABEL,
        "Linux only: in front of the sentence that a yes also switches on the accessibility support of the desktop.":
        "Accessibility",
    Account = "account", LABEL,
        "In front of the account that a login belongs to, such as \"work\".":
        "Account",
    AccountWithoutJunk { account: Option<Name>, address: Option<Name>, number: Option<u64> } = "account_without_junk", LABEL,
        "A row to pick in the list of mailboxes: every mailbox of this account but the ones for junk and trash. \"address\" is only there to tell accounts of the same name apart. Without \"account\" it has no readable name, and \"number\" counts such accounts if there are several.":
        format!("{} · {EVERY_MAILBOX}", mail_account(account.as_ref(), address.as_ref(), *number)),
    AddedAsAListItem = "added_as_a_list_item", SENTENCE,
        "On the preview of appending to a note: the new text is added as a list item.":
        "Added as a list item.",
    AddedAsAnUntickedItem = "added_as_an_unticked_item", SENTENCE,
        "On the preview of appending to a note: the new text is added as an unchecked checklist item.":
        "Added as an unticked item.",
    AllChats = "all_chats", LABEL,
        "The only row on the card for Messages: a yes covers every chat.":
        "All chats",
    AllPublicWebsitesInBrowser { browser: WhichBrowser } = "all_public_websites_in_browser", SENTENCE,
        "On the Permissions page: all public websites count, in the Fonso's own browser or the person's Chrome.":
        format!("All public websites, in {}.", browser.in_permission()),
    AllPublicWebsitesPermission { access: PermissionAccess } = "all_public_websites_permission", LABEL,
        "On the Permissions page: the heading of a row for all public websites, with its level of access.":
        format!("All public websites: {}", access.name()),
    Allow = "allow", BUTTON,
        "The answer that allows what the card asks, on a card with one such answer.":
        "Allow",
    AllowAbility { ability: Ability } = "allow_ability", TITLE,
        "The title of the card that asks whether an ability is switched on for a Fonso, if the name of the Fonso isn't known.":
        format!("Allow {ability}?"),
    AllowAccessInYourChrome = "allow_access_in_your_chrome", TITLE,
        "The title of the card that asks what a Fonso may do on a website in the person's own Chrome.":
        "Allow access in your Chrome",
    AllowAppControl = "allow_app_control", TITLE,
        "The title of the card that asks whether a Fonso may use an app.":
        "Allow app control",
    AllowBrowserAccess = "allow_browser_access", TITLE,
        "The title of the card that asks what a Fonso may do on a website with its own browser.":
        "Allow browser access",
    AllowInAppForAWhile { app: Option<Name>, time: Duration } = "allow_in_app_for_a_while", BUTTON,
        "The answer that lets a Fonso use the mouse in this app for the given time. The name can be missing.":
        format!("Allow in {} for {}", app_name(app), minutes(time)),
    AllowMouseAndKeyboard = "allow_mouse_and_keyboard", TITLE,
        "The title of the card that asks whether a Fonso may move the real pointer and type into any app.":
        "Allow mouse and keyboard control",
    AllowMouseInApp { app: Option<Name>, time: Duration } = "allow_mouse_in_app", TITLE,
        "The title of the card that asks whether a Fonso may use the mouse in one app for the given time. The name can be missing.":
        format!("Allow mouse control in {} for {}", app_name(app), minutes(time)),
    AllowOnListedSitesForAWhile { time: Duration } = "allow_on_listed_sites_for_a_while", BUTTON,
        "The answer that allows the access for at most the given time, if the names of the sites are too long for a button. They stand below it.":
        format!("Allow for up to {} on the sites named below", minutes(time)),
    AllowOnPublicSitesForAWhile { time: Duration } = "allow_on_public_sites_for_a_while", BUTTON,
        "The answer that allows the access on every public site for at most the given time.":
        format!("Allow on all public websites for up to {}", minutes(time)),
    AllowOnSitesForAWhile { sites: Names, time: Duration } = "allow_on_sites_for_a_while", BUTTON,
        "The answer that allows the access on these sites for at most the given time.":
        format!("Allow on {sites} for up to {}, without subdomains", minutes(time)),
    AllowOnce = "allow_once", BUTTON,
        "The answer that allows only the one change to an event, reminder, contact or note shown on the card.":
        "Allow once",
    AllowThisCallOnce = "allow_this_call_once", BUTTON,
        "The answer that lets a Fonso use the app for this one step only.":
        "Allow once, only for this one action",
    AllowThisTakeoverOnce = "allow_this_takeover_once", BUTTON,
        "The answer that lets a Fonso use the mouse and keyboard for this one step only.":
        "Allow your mouse and keyboard once, only for this one action",
    AllowUntilAppCloses = "allow_until_app_closes", BUTTON,
        "The answer that lets a Fonso use the app that is running now. Once that app has closed, the Fonso has to ask again.":
        "Allow until the app closes",
    AlwaysAllowApp { app: Option<Name> } = "always_allow_app", BUTTON,
        "The answer that lets a Fonso use this app until the person takes it back. The name can be missing.":
        format!("Always allow {}", app_name(app)),
    AlwaysAllowChange { change: StandingChange } = "always_allow_change", BUTTON,
        "The answer that approves this edit and lets the Fonso make the same kind of change in the same list, calendar, contacts place or folder without asking again.":
        format!("Always allow {} in {}", change.ongoing(), change.place()),
    AlwaysAllowChangeNote { change: StandingChange } = "always_allow_change_note", SENTENCE,
        "On a preview with an Always allow answer: explain that it also approves this change and lasts until taken back in Permissions.":
        format!("“Always allow” also approves this change. This Fonso can then go on {} in {} without asking, until you revoke that in Permissions.", change.ongoing(), change.place()),
    AlwaysAllowComputer = "always_allow_computer", BUTTON,
        "The answer that lets a Fonso use every app but terminals, the mouse and the keyboard until the person takes it back.":
        "Always allow the whole computer, except terminals",
    AlwaysAllowEmailsTo { fonso: Option<Fonso>, address: Name, r#where: Where } = "always_allow_emails_to", BUTTON,
        "This answer sends the email and lets this Fonso send new emails from the same sender address to this exact recipient without asking. It does not cover replies. The Fonso's name can be missing. With this_computer the permission applies only here.":
        format!(
            "Send, and always allow {} to email {address}{}",
            fonso.as_ref().map_or("this Fonso", |fonso| &fonso.name),
            r#where.suffix()
        ),
    AlwaysAllowOnListedSites { r#where: Where } = "always_allow_on_listed_sites", BUTTON,
        "The answer that allows the access until the person takes it back, if the names of the sites are too long for a button. They stand below it.":
        format!("Always allow on the sites named below{}", r#where.suffix()),
    AlwaysAllowOnPublicSites { r#where: Where } = "always_allow_on_public_sites", BUTTON,
        "The answer that allows the access on every public site until the person takes it back.":
        format!("Always allow on all public websites{}", r#where.suffix()),
    AlwaysAllowOnSites { sites: Option<Names>, domains: Option<Names>, r#where: Where } = "always_allow_on_sites", BUTTON,
        "The answer that allows the access until the person takes it back. \"domains\" are sites that include their subdomains, \"sites\" only count exactly. At least one of the two is there. \"where\" is \"this_computer\" if it counts on this one only although the person has others.":
        always_on_sites(domains.as_ref(), sites.as_ref(), *r#where),
    AnAppWithoutAReadableName = "an_app_without_a_readable_name", VALUE,
        "What the card is about, where another card has the name of an app: this app has no name that could be shown.":
        UNNAMED_APP,
    AnotherAccount { number: Option<u64> } = "another_account", LABEL,
        "A mail account without a readable name, as a row or in front of the name of its mailbox. \"number\" counts such accounts if there are several.":
        mail_account(None, None, *number),
    App = "app", LABEL,
        "In front of what identifies an app on this computer, such as com.example.Editor or a path.":
        "App",
    AppByIdentifier { app: Name } = "app_by_identifier", LABEL,
        "On the Permissions page: below an app's name, which app the permission covers by its identifier.":
        format!("The app {app}"),
    ApplicationChanged = "application_changed", LABEL,
        "In front of the warning that an app is no longer signed as it was when the person approved it.":
        "This app has changed",
    AppsItMayUse = "apps_it_may_use", LABEL,
        "Above the list of apps to pick from when an ability is switched on.":
        "Apps it may use",
    AskForApp { app: Option<Name> } = "ask_for_app", SENTENCE,
        "The question on the card that asks whether a Fonso may use this app. The name can be missing.":
        format!("Allow access to {}?", app_name(app)),
    AskForMoreWebsiteAccess { browser: WhichBrowser, access: MoreAccess, public: PublicAccess } = "ask_for_more_website_access", SENTENCE,
        "The question on the card of a website if the Fonso can already read it. \"browser\" is the one of the Fonso or the person's own Chrome. \"public\" is what an answer for all public sites allows there, and with \"none\" the card has no such answer. \"full\" includes signing in and paying.":
        match access {
            MoreAccess::Edit => website_question(browser, "increase access to Edit", false, public),
            MoreAccess::Full => website_question(browser, "switch to Full site access", true, public),
        },
    AskForMouseAndKeyboard = "ask_for_mouse_and_keyboard", SENTENCE,
        "The question on the card that asks whether a Fonso may move the real pointer and type into any app.":
        "Allow control of your mouse and keyboard?",
    AskForMouseInApp { app: Option<Name>, time: Duration } = "ask_for_mouse_in_app", SENTENCE,
        "The question on the card that asks whether a Fonso may use the mouse in one app for the given time. The name can be missing.":
        format!("Allow use of your mouse in {} for {}?", app_name(app), minutes(time)),
    AskForWebsiteAccess { browser: WhichBrowser, access: SiteAccess, public: PublicAccess } = "ask_for_website_access", SENTENCE,
        "The question on the card of a website. \"browser\" is the one of the Fonso or the person's own Chrome. \"public\" is what an answer for all public sites allows there, and with \"none\" the card has no such answer. \"full\" includes signing in and paying.":
        match access {
            SiteAccess::Browse => website_question(browser, "allow Browse access", false, public),
            SiteAccess::Edit => website_question(browser, "allow Edit access", false, public),
            SiteAccess::Full => website_question(browser, "allow Full site access", true, public),
        },
    AskToChangeItem { change: Operation } = "ask_to_change_item", SENTENCE,
        "The question on a card to make one change to an event, reminder, contact or note. The operation is the kind of change, not the item's name.":
        organizer::question(*change),
    AskToClearTheRecord = "ask_to_clear_the_record", SENTENCE,
        "Asks whether to clear the record that says the last Fonso browser may still be running. This keeps the browser profile and its sign-ins.":
        "Forget the last Fonso browser, so that a new one can open?",
    AskToCopyLogin { site: Name } = "ask_to_copy_login", SENTENCE,
        "The question on the card that asks whether the login for this site is copied from the person's browser.":
        format!("Copy your {site} login into the Fonso browser?"),
    AskToSaveLogin { site: Name } = "ask_to_save_login", SENTENCE,
        "The question on the card before the person signs in to a site in a new window, so that Fonsos can use that login later.":
        format!("Save your {site} login in the Credential Vault?"),
    AskToSendThisEmail = "ask_to_send_this_email", SENTENCE,
        "The question on the card that shows a whole email before it is sent.":
        "Send this email with Apple Mail?",
    AskToUseProfilesHere = "ask_to_use_profiles_here", SENTENCE,
        "The question on the card for when the folder of the Fonso browser was moved or restored.":
        "Use the Fonso browser profiles at their new location?",
    BeforeClearing = "before_clearing", LABEL,
        "In front of what still happens after a yes, before the record is cleared.":
        "Before that",
    BlockEmail = "block_email", LABEL,
        "On the Permissions page: the heading of a row that refuses sending email.":
        "Block email",
    BlockEmailAnywhere = "block_email_anywhere", LABEL,
        "On the Permissions page: sending email with Apple Mail is refused for all accounts and recipients, with no recipient named in the refusal.":
        "Block email with Apple Mail, from any account",
    BlockEmailAnywhereTo { to: Name } = "block_email_anywhere_to", LABEL,
        "On the Permissions page: sending email with Apple Mail to this address is refused from any account.":
        format!("Block email to {to} with Apple Mail, from any account"),
    BlockEmailAnywhereToAnyone = "block_email_anywhere_to_anyone", LABEL,
        "On the Permissions page: sending email with Apple Mail is refused to anyone, from any account.":
        "Block email to anyone with Apple Mail, from any account",
    BlockEmailAnywhereToDomain { domain: Name } = "block_email_anywhere_to_domain", LABEL,
        "On the Permissions page: sending email with Apple Mail to anyone at this domain is refused from any account.":
        format!("Block email to anyone at {domain} with Apple Mail, from any account"),
    BlockEmailFromThisAccount = "block_email_from_this_account", LABEL,
        "On the Permissions page: below the heading of an email refusal for one account on this computer.":
        "Block email from this account",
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
    CalendarsItMayRead = "calendars_it_may_read", LABEL,
        "Above the list of calendars to pick from when an ability is switched on.":
        "Calendars it may read",
    CanRead = "can_read", SENTENCE,
        "What an ability can do in the apps and websites that it may use: only read them.":
        "It can read.",
    CanReadAndAct = "can_read_and_act", SENTENCE,
        "What an ability can do in the apps and websites that it may use: read them and also operate them.":
        "It can read, and press, fill and type.",
    CardAllowAlways { r#where: Where } = "card_allow_always", BUTTON,
        "Answer on a website or app approval card. The optional wording for this_computer says it is only for the current computer.":
        format!("Always allow{}", r#where.suffix()),
    CardAllowForMinutes { time: Duration } = "card_allow_for_minutes", BUTTON,
        "Answer on a website, app or mouse approval card, with the time in minutes.":
        format!("Allow for {}", minutes(time)),
    CardAllowOnce = "card_allow_once", BUTTON,
        "Answer on an app or mouse and keyboard approval card granting only this use.":
        "Allow once",
    CardAllowPublicAlways { r#where: Where } = "card_allow_public_always", BUTTON,
        "Answer on a website approval card for all public websites. The optional wording for this_computer says it is only for the current computer.":
        format!("Always allow on all public websites{}", r#where.suffix()),
    CardAllowPublicForMinutes { time: Duration } = "card_allow_public_for_minutes", BUTTON,
        "Answer on a website approval card for all public websites, with the time in minutes.":
        format!("Allow on all public websites for {}", minutes(time)),
    CardAllowUntilClosed = "card_allow_until_closed", BUTTON,
        "Answer on an app approval card granting access until the running app closes.":
        "Allow until it closes",
    CardAppAccess = "card_app_access", SENTENCE,
        "Text below an app approval card's title, describing what access to the app includes.":
        "It can read this app and act in it.",
    CardAppAccessNamed { fonso: Option<Fonso> } = "card_app_access_named", SENTENCE,
        "Text below the title of the approval card for an app whose signature has changed, after the sentence about the signature. It names the Fonso, because 'it' would mean the app there. With no fonso use 'This Fonso'.":
        format!("{} can read this app and act in it.", fonso.as_ref().map_or("This Fonso", |fonso| &fonso.name)),
    CardAppFilesCanChange = "card_app_files_can_change", SENTENCE,
        "Text below an app approval card's title when other programs can change the app's files and approval is limited to this running process.":
        "Other programs can change this app's files, so this ends when it closes.",
    CardAppQuestion { fonso: Option<Fonso>, app: Option<Name> } = "card_app_question", TITLE,
        "Title of an app approval card. With no fonso use 'this Fonso'; app is absent when there is no readable name.":
        format!("Let {} use {}?", approval::who(fonso), app_name(app)),
    CardAppSignatureChanged = "card_app_signature_changed", SENTENCE,
        "First text below the title when the app's signature differs from the one already approved.":
        "This app's signature has changed since you allowed it. It may not be the same app any more.",
    CardBrowserForgetQuestion = "card_browser_forget_question", TITLE,
        "Title of the approval card when the last Fonso browser could not be confirmed closed.":
        "Forget the last Fonso browser, so that a new one can open?",
    CardBrowserForgetRecheck = "card_browser_forget_recheck", SENTENCE,
        "Text below the browser recovery approval card's title explaining that the check is repeated before clearing the launch record.":
        "After a restart, CortexKit couldn't confirm that the last one had closed. It checks once more before it forgets it.",
    CardBrowserProfilesKept { count: u64 } = "card_browser_profiles_kept", SENTENCE,
        "Text below the moved Fonso browser profiles approval card's title. Count is the number of profiles kept.":
        format!("Keeps {}.", counted_noun("browser profile", *count)),
    CardBrowserProfilesQuestion = "card_browser_profiles_question", TITLE,
        "Title of the approval card when the Fonso browser folder has moved.":
        "Use the Fonso browser profiles at their new location?",
    CardBrowserStarted = "card_browser_started", LABEL,
        "Label of the row with the time when the last Fonso browser was started.":
        "Started",
    CardChatWriteAsYou = "card_chat_write_as_you", SENTENCE,
        "On a chat app approval card or a website approval card for writing in the person's Chrome. It means the Fonso, and there means Slack, Discord or Telegram.":
        "It can write to anybody there in your name, also to your other Fonsos.",
    CardComputerAlways = "card_computer_always", BUTTON,
        "Answer on an app or mouse approval card granting lasting access to the computer except terminals.":
        "Always allow the whole computer, except terminals",
    CardComputerAlwaysDetail = "card_computer_always_detail", SENTENCE,
        "Second line of the lasting whole-computer answer, which excludes terminals.":
        "Every other app, with your mouse and keyboard.",
    CardComputerAlwaysExceptionsDetail = "card_computer_always_exceptions_detail", SENTENCE,
        "Second line of the lasting whole-computer answer, listing the apps this answer does not cover.":
        "Every app, with your mouse and keyboard. It still asks you for terminals, Slack, Discord and Telegram.",
    CardComputerAlwaysWithExceptions = "card_computer_always_with_exceptions", BUTTON,
        "Answer on an app or mouse approval card granting lasting access to the computer, except the apps listed below the button.":
        "Always allow the whole computer, with exceptions",
    CardComputerForMinutes { time: Duration } = "card_computer_for_minutes", BUTTON,
        "Answer on an app or mouse approval card granting access to the whole computer for the given time.":
        format!("Allow the whole computer for {}", minutes(time)),
    CardComputerForMinutesDetail = "card_computer_for_minutes_detail", SENTENCE,
        "Second line of the timed whole-computer answer. A separate sentence explains terminal access unless the card already says it.":
        "Every app, with your mouse and keyboard.",
    CardLoginCaptureQuestion { site: Name } = "card_login_capture_question", TITLE,
        "Title of the approval card asking to save the named site's login in the Credential Vault.":
        format!("Save your {site} login in the Credential Vault?"),
    CardLoginCopyAccess { fonso: Option<Fonso> } = "card_login_copy_access", SENTENCE,
        "Text below the copy-login approval card's title. With no fonso use 'This Fonso'. The Fonso gets to use the site but can't access the cookies themselves.":
        format!("{} can then use this site as you. It can't read the cookies themselves.", fonso.as_ref().map_or("This Fonso", |fonso| &fonso.name)),
    CardLoginCopyQuestion { site: Name } = "card_login_copy_question", TITLE,
        "Title of the approval card asking to copy the named site's login into the Fonso browser.":
        format!("Copy your {site} login into the Fonso browser?"),
    CardLoginMaySignOut = "card_login_may_sign_out", SENTENCE,
        "Text below the save-login approval card's title explaining that some sites only allow one sign-in at a time.":
        "Some sites then sign you out in your other browsers.",
    CardLoginNewWindow = "card_login_new_window", SENTENCE,
        "Text below the save-login approval card's title describing where the person signs in.":
        "You sign in yourself, in a new browser window.",
    CardLoginWindowsBackup = "card_login_windows_backup", SENTENCE,
        "Text below the Windows save-login approval card's title about the temporary sign-in folder and third-party backup programs.":
        "On Windows, the temporary sign-in folder isn't excluded from backup programs other than Windows' own, for the few minutes it exists.",
    CardMouseAppFront { app: Option<Name> } = "card_mouse_app_front", SENTENCE,
        "Text below the scoped mouse approval card's title about the named app; app is absent when there is no readable name.":
        format!("{} may come to the front.", app.as_ref().map_or("This app", |app| &app.0)),
    CardMouseAppQuestion { fonso: Option<Fonso>, app: Option<Name>, time: Duration } = "card_mouse_app_question", TITLE,
        "Title of a scoped mouse approval card; with no fonso use 'this Fonso', and app is absent when there is no readable name.":
        format!("Let {} use your mouse in {} for {}?", approval::who(fonso), app_name(app), minutes(time)),
    CardMouseKeyboardAccess = "card_mouse_keyboard_access", SENTENCE,
        "Text below the mouse and keyboard approval card's title, describing what access includes.":
        "It can bring any app to the front, type, and move your pointer.",
    CardMouseKeyboardQuestion { fonso: Option<Fonso> } = "card_mouse_keyboard_question", TITLE,
        "Title of a mouse and keyboard approval card; with no fonso use 'this Fonso'.":
        format!("Let {} use your mouse and keyboard?", approval::who(fonso)),
    CardMouseStop = "card_mouse_stop", SENTENCE,
        "Text below the mouse or mouse and keyboard approval card's title explaining how to stop the Fonso.":
        "Move the mouse or press a key to stop it.",
    CardSharedRuntime { app: Option<Name> } = "card_shared_runtime", SENTENCE,
        "Text below an app approval card's title when the program can host other apps; app is absent when it has no readable name.":
        format!("Different apps can run in {}. Your yes covers all of them.", app_name(app)),
    CardSiteBrowse = "card_site_browse", SENTENCE,
        "Text below a Browse website approval card's title, describing what Browse includes.":
        "It can read pages and use ordinary links and buttons.",
    CardSiteBrowseAlready = "card_site_browse_already", SENTENCE,
        "Text below an Edit website approval card's title if the Fonso can already Browse.":
        "So far it can only browse there.",
    CardSiteBrowseCanSave = "card_site_browse_can_save", SENTENCE,
        "Text below a Browse website approval card's title, warning that the website can save something when clicked.":
        "A click can already save something on some sites.",
    CardSiteChrome = "card_site_chrome", SENTENCE,
        "First text below a website approval card's title when the Fonso uses the person's Chrome.":
        "In your Chrome, signed in as you.",
    CardSiteEdit = "card_site_edit", SENTENCE,
        "Text below an Edit website approval card's title, describing what Edit includes and when it asks again.":
        "It can read, click and fill in fields. It asks again before it sends a form, as far as the browser can tell.",
    CardSiteEditCanSave = "card_site_edit_can_save", SENTENCE,
        "Text below an Edit website approval card's title, warning that the website can save something on clicks and typing.":
        "Clicks and typing can already save something on some sites.",
    CardSiteEditIfAllowed = "card_site_edit_if_allowed", SENTENCE,
        "Text below an Edit website approval card's title, right after the sentence that the Fonso can only browse there so far. It describes what Edit would include and when it asks again.":
        "If you allow it, it can read, click and fill in fields. It asks again before it sends a form, as far as the browser can tell.",
    CardSiteFull = "card_site_full", SENTENCE,
        "Text below a Full website approval card's title, describing what complete access includes.":
        "Everything you can do there, including signing in, paying, sending and posting.",
    CardSiteLocalNetwork { fonso: Option<Fonso> } = "card_site_local_network", SENTENCE,
        "Text below a website approval card's title when the page also shows content from the person's own network; with no fonso use 'This Fonso'.":
        format!("The page also shows content from your own network. {} would see that, too.", fonso.as_ref().map_or("This Fonso", |fonso| &fonso.name)),
    CardSiteOwnBrowser = "card_site_own_browser", SENTENCE,
        "First text below a website approval card's title when the Fonso uses its own browser.":
        "In its own browser.",
    CardSitePublicChatException = "card_site_public_chat_exception", SENTENCE,
        "Below either all-public-websites answer. It means the Fonso. The person must separately approve access to type on these chat sites.":
        "In Slack, Discord and Telegram, it still asks you before it types.",
    CardSitePublicTypeNotSend = "card_site_public_type_not_send", SENTENCE,
        "Second line of an all-public-websites answer when the title asks for Full but the answer covers Edit only.":
        "There it can type, but not send.",
    CardSiteQuestion { fonso: Option<Fonso>, access: SiteAccess, sites: Names } = "card_site_question", TITLE,
        "Title of a website approval card with the names of all sites. With no fonso use 'this Fonso'; access is Browse, Edit or Full.":
        approval::website_question(fonso, *access, sites),
    CardSiteQuestionCount { fonso: Option<Fonso>, access: SiteAccess, count: u64 } = "card_site_question_count", TITLE,
        "Title of a website approval card for two or more sites when the names won't fit and stand in a separate row. With no fonso use 'this Fonso'; access is Browse, Edit or Full.":
        approval::website_question(fonso, *access, &format_args!("these {count} sites")),
    CardSiteQuestionThis { fonso: Option<Fonso>, access: SiteAccess } = "card_site_question_this", TITLE,
        "Title of a website approval card for one site whose name won't fit and stands in a separate row. With no fonso use 'this Fonso'; access is Browse, Edit or Full.":
        approval::website_question(fonso, *access, &"this site"),
    CardSiteSubdomains { sites: SiteCount } = "card_site_subdomains", SENTENCE,
        "Second line of a lasting site answer which covers the subdomains of all sites. Use its for one site, their for several.":
        match sites { SiteCount::One => "Also on its subdomains.", SiteCount::Several => "Also on their subdomains." },
    CardSiteSubdomainsOfDomains { domains: Names } = "card_site_subdomains_of_domains", SENTENCE,
        "Second line of a lasting site answer that includes named domains and their subdomains, not only the hosts requested. Use its for one, their for more than one.":
        format!("Also on {domains} and {} subdomains.", if domains.0.len() == 1 { "its" } else { "their" }),
    CardSiteSubdomainsSome { sites: Names } = "card_site_subdomains_some", SENTENCE,
        "Second line of a lasting site answer when subdomains count only for the listed names.":
        format!("Also on the subdomains of {sites}."),
    CardSites = "card_sites", LABEL,
        "Label of the row listing the sites when the title only gives their count.":
        "Sites",
    CardTerminalAccess = "card_terminal_access", SENTENCE,
        "Text below a terminal card's title or second line of the timed whole-computer answer: terminal access can run commands as the person.":
        "In a terminal it can run any command as you.",
    Change = "change", LABEL,
        "The label of the preview that shows the proposed change to an event, reminder, contact or note.":
        "Change",
    ChangeCannotBeUndone { item: ChangeItem } = "change_cannot_be_undone", SENTENCE,
        "On a deletion preview: the item may have details not shown, and the deletion can't be undone in Alfonso.":
        format!("The {} may have details that aren't shown here. This can't be undone in Alfonso.", item.noun()),
    ChangeItem { change: Operation } = "change_item", TITLE,
        "The title of a card asking about one change to an event, reminder, contact or note. The operation is the kind of change, not the item's name.":
        organizer::title(*change),
    ChangePermission { change: ListedChange } = "change_permission", LABEL,
        "On the Permissions page: the heading of a standing approval for this kind of change. Its place is shown on a separate line.":
        change.action(),
    ChangePermissionPlace { kind: ChangePlace, place: Option<Name>, account: Option<Name> } = "change_permission_place", LABEL,
        "On the Permissions page: the list, calendar, contacts place or folder covered by the approval. An unnamed place reads Untitled. The account follows in parentheses when known.":
        format!("{} “{}”{}", kind.label(), place.as_ref().map_or("Untitled", |name| &name.0), account.as_ref().map_or_else(String::new, |account| format!(" ({account})"))),
    ChatsItMayRead = "chats_it_may_read", LABEL,
        "Above the list of chats to pick from when an ability is switched on.":
        "Chats it may read",
    Checked = "checked", LABEL,
        "In front of what was found when it was checked whether the last Fonso browser still runs.":
        "What the check found",
    ChecksRunAgain = "checks_run_again", SENTENCE,
        "After a yes it's checked once more whether the last Fonso browser still runs. If it does, nothing is cleared.":
        "These checks run again.",
    ChoosePeopleInAbilities { ability: Ability } = "choose_people_in_abilities", SENTENCE,
        "The card for Messages only offers all chats. On the page Abilities the person can pick single people instead.":
        format!("To choose specific people instead, turn {ability} on in Abilities."),
    ClearIt = "clear_it", BUTTON,
        "This answer clears the last browser launch record after another check that the browser has closed. It keeps the profile and sign-ins.":
        "Forget it",
    Commands = "commands", LABEL,
        "In front of the sentence that a Fonso can run commands in a terminal.":
        "Commands",
    ContactGroupsItMayRead = "contact_groups_it_may_read", LABEL,
        "Above the list of contact groups to pick from when an ability is switched on.":
        "Contact groups it may read",
    ContactLeavesEveryGroup = "contact_leaves_every_group", SENTENCE,
        "On a contact deletion preview: every group and the account lose the contact, not just the named place.":
        "This removes the contact from its account and from every group it is in, not only from the place on this card.",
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
    CreateDraftInMail = "create_draft_in_mail", LABEL,
        "A row to pick when an ability is switched on: it may put drafts into Apple Mail.":
        "Create draft emails in Mail",
    Decline = "decline", BUTTON,
        "The answer that leaves an ability switched off.":
        "Decline",
    DifferentAppsRunInIt = "different_apps_run_in_it", SENTENCE,
        "Below the answer for a program such as Python or Java, because a yes for it covers each app that runs in it.":
        "Different apps can run in this program. Your yes covers all of them.",
    DomainsAre { domains: Names } = "domains_are", SENTENCE,
        "Below an answer whose button has no room for them: the sites that include their subdomains.":
        format!("Sites with their subdomains: {domains}"),
    DontAllow = "dont_allow", BUTTON,
        "The answer that turns down what the card asks.":
        "Don't allow",
    DontSend = "dont_send", BUTTON,
        "On the card with a whole email: the answer that doesn't send it.":
        "Don't send",
    Email = "email", LABEL,
        "In front of the whole email or reply that the person is asked to send.":
        "Email",
    EndsEarlyAfterARestart = "ends_early_after_a_restart", SENTENCE,
        "Below an answer for a while: it ends before its time if this part of CortexKit restarts.":
        "Ends early if Browser and Computer Use restarts.",
    ExportPhotoshopDocument = "export_photoshop_document", LABEL,
        "A command that saves an open Photoshop document as a picture in the named folder.":
        "Export an open Photoshop document to Pictures › Alfonso",
    FixTheFonsoBrowser = "fix_the_fonso_browser", TITLE,
        "The title of the card for when the Fonso browser doesn't open, because it may still be running since before a restart.":
        "Fix the Fonso browser",
    From = "from", LABEL,
        "In front of where the login is copied from.":
        "Copied from",
    FrontAndPointerInAnyApp = "front_and_pointer_in_any_app", SENTENCE,
        "What the person allows on the card about their mouse and keyboard.":
        "Bringing apps to the front, typing into them and moving your real pointer, in any app on the screen.",
    ISignInMyself = "i_sign_in_myself", BUTTON,
        "The answer that copies nothing: the person signs in to the site in the Fonso browser.":
        "I'll sign in myself",
    InANewEmptyWindow { system: CaptureSystem } = "in_a_new_empty_window", SENTENCE,
        "Where the person signs in when a login is saved. The word \"windows\" adds that on Windows the temporary folder of the sign-in can get into backups.":
        match system {
            CaptureSystem::Any => "You sign in in a new, empty browser window. Your own browser is not touched.",
            CaptureSystem::Windows => "You sign in in a new, empty browser window. Your own browser is not touched. On Windows, the temporary sign-in folder isn't excluded from backup programs other than Windows' own, for the few minutes it exists.",
        },
    InYourLoginStore = "in_your_login_store", SENTENCE,
        "Where a saved login is kept: in the Credential Vault on this computer.":
        "In the Credential Vault on this computer.",
    InviteesMayBeNotified = "invitees_may_be_notified", SENTENCE,
        "On an event change preview: Calendar may notify the people invited to the event.":
        "The invitees may be notified.",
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
    LetFonsoUseAbility { fonso: Fonso, ability: Ability } = "let_fonso_use_ability", TITLE,
        "The title of the card that asks whether an ability is switched on for this Fonso.":
        format!("Let {} use {ability}?", fonso.name),
    Limit = "limit", LABEL,
        "In front of what an answer doesn't change.":
        "What it affects",
    Location = "location", LABEL,
        "In front of the path of the folder where the Fonso browser is now.":
        "New location",
    MailItMayRead = "mail_it_may_read", LABEL,
        "Mac only: above the list of mail accounts and their mailboxes to pick from when an ability is switched on.":
        "Mail it may read",
    MailboxesItMayRead = "mailboxes_it_may_read", LABEL,
        "Windows only: above the list of mailboxes to pick from when an ability is switched on.":
        "Mailboxes it may read",
    MapPlaceRemoved = "map_place_removed", SENTENCE,
        "On an event edit preview: the location's map place is removed, even if the location still has text.":
        "The event's location is also a place on the map. This change removes that place and leaves only the text of the location, if there is any.",
    MaySignYouOutElsewhere = "may_sign_you_out_elsewhere", SENTENCE,
        "What saving a login can do to the person's other browsers.":
        "Some sites allow one sign-in at a time; signing in here may sign you out of this site in your other browsers.",
    MaySubmitForms { forms: Forms } = "may_submit_forms", SENTENCE,
        "On the Permissions page: these are all the kinds of form the permission also allows submitting.":
        format!("It may submit {forms}."),
    MouseByIdentifier { app: Name } = "mouse_by_identifier", LABEL,
        "On the Permissions page: below a mouse permission's heading, which app it covers by its identifier.":
        format!("Using your mouse in the app {app}"),
    MouseControlInApp { app: Option<Name> } = "mouse_control_in_app", LABEL,
        "On the Permissions page: the heading of a mouse permission for one app. The name can be missing.":
        format!("Mouse control in {}", app_name(app)),
    MouseInAppCovers { app: Option<Name>, time: Duration } = "mouse_in_app_covers", SENTENCE,
        "What the person allows on the card about the mouse in one app for the given time. The name can be missing.":
        format!(
            "This covers the use of your mouse in {} for the next {}. This app may come to the front during that time.",
            app_name(app),
            minutes(time)
        ),
    NamedAccessCovers { access: SiteAccess } = "named_access_covers", SENTENCE,
        "Below an answer: the kind of access, and what a Fonso can do with it.":
        format!("{}: {}", access.name(), access.covers()),
    NoAlertForDueTime = "no_alert_for_due_time", SENTENCE,
        "On the preview of creating a reminder with a due time: creating it doesn't add an alert.":
        "No alert is added for the due time.",
    NoCookieIsRead = "no_cookie_is_read", SENTENCE,
        "What the person can rely on when a login is copied. A login is kept in cookies.":
        "The Fonso can then use this site as you. No Fonso or worker reads the cookies themselves.",
    NotAudited = "not_audited", SENTENCE,
        "The ability comes from another publisher, and CortexKit hasn't looked through it.":
        "Not audited by CortexKit.",
    NoteFoldersItMayRead = "note_folders_it_may_read", LABEL,
        "Above the list of folders in Apple Notes to pick from when an ability is switched on.":
        "Note folders it may read",
    NotesKeepsRecentlyDeleted = "notes_keeps_recently_deleted", SENTENCE,
        "On a note deletion preview: Notes keeps the deleted note in its Recently Deleted folder for up to 30 days.":
        "Notes keeps the note in Recently Deleted for up to 30 days.",
    NothingWouldBeDifferent { item: UnchangedItem } = "nothing_would_be_different", SENTENCE,
        "On a preview with no differences between the item as it is and the proposed result.":
        format!("Nothing in this {} would be different.", ChangeItem::from(*item).noun()),
    NounApp = "noun_app", VALUE,
        "One app, as it stands in a sentence such as \"Choose at least one … first\".":
        "app",
    NounCalendar = "noun_calendar", VALUE,
        "One calendar, as it stands in a sentence such as \"Choose at least one … first\".":
        "calendar",
    NounChat = "noun_chat", VALUE,
        "One chat, as it stands in a sentence such as \"Choose at least one … first\".":
        "chat",
    NounCommand = "noun_command", VALUE,
        "A single command that can be sent to another app.":
        "command",
    NounContactGroup = "noun_contact_group", VALUE,
        "One contact group, as it stands in a sentence such as \"Choose at least one … first\".":
        "contact group",
    NounMailCommand = "noun_mail_command", VALUE,
        "One thing an ability may do in Apple Mail, as it stands in a sentence such as \"Choose at least one … first\".":
        "command",
    NounMailbox = "noun_mailbox", VALUE,
        "One mailbox, as it stands in a sentence such as \"Choose at least one … first\".":
        "mailbox",
    NounNoteFolder = "noun_note_folder", VALUE,
        "One folder in Apple Notes, as it stands in a sentence such as \"Choose at least one … first\".":
        "note folder",
    NounReminderList = "noun_reminder_list", VALUE,
        "One reminder list, as it stands in a sentence such as \"Choose at least one … first\".":
        "reminder list",
    NounSite = "noun_site", VALUE,
        "One website, as it stands in a sentence such as \"Choose at least one … first\".":
        "site",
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
    OrganizerTurnOnReadOnly = "organizer_turn_on_read_only", SENTENCE,
        "On the permission card that turns on a personal store which also has change operations.":
        "This gives the Fonso read access only. Making changes is a separate setting.",
    OtherBrowsers = "other_browsers", LABEL,
        "In front of what saving a login can do to the person's other browsers.":
        "Other browsers",
    OtherProgramsCanChangeIt = "other_programs_can_change_it", SENTENCE,
        "Windows only: below an answer that counts until the app closes, as the reason why it can't count for longer.":
        "Other programs can change this app's files.",
    PermissionCatchingUp = "permission_catching_up", SENTENCE,
        "On the Permissions page, below a shared permission that is on hold while this computer checks for changes.":
        "This permission is on hold while this computer checks for changes.",
    PhotoshopCommands = "photoshop_commands", LABEL,
        "Above the commands the person may allow the ability to send to Photoshop.":
        "Photoshop commands",
    PhotoshopExportLocation = "photoshop_export_location", SENTENCE,
        "Where the Photoshop export ability saves the pictures it exports.":
        "Saves an open Photoshop document as a picture in Pictures › Alfonso.",
    PhotoshopPermissionPrompt = "photoshop_permission_prompt", SENTENCE,
        "What macOS asks the first time a command reaches Photoshop.":
        "macOS asks once whether Browser and Computer Use may control Photoshop.",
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
    PublisherAndVersion { publisher: Name, version: Name } = "publisher_and_version", VALUE,
        "Who made the ability and which version it is, such as @example and 1.2.0.":
        format!("{publisher} · version {version}"),
    ReadingAndActingInApp = "reading_and_acting_in_app", SENTENCE,
        "What the person allows on the card of an app.":
        "Reading and acting inside this app.",
    ReminderListsItMayRead = "reminder_lists_it_may_read", LABEL,
        "Above the list of reminder lists to pick from when an ability is switched on.":
        "Reminder lists it may read",
    SaveALogin = "save_a_login", TITLE,
        "The title of the card before the person signs in to a site so that the login can be saved.":
        "Save a login",
    SeePhotoshopDocuments = "see_photoshop_documents", LABEL,
        "A command that lists the names of open Photoshop documents.":
        "See the names of documents open in Photoshop",
    Send = "send", BUTTON,
        "On the card with a whole email: the answer that sends it.":
        "Send",
    SendEmail = "send_email", LABEL,
        "On the Permissions page: the heading of a row that allows sending email from one account on this computer.":
        "Send email",
    SendEmailFromThisAccount = "send_email_from_this_account", LABEL,
        "On the Permissions page: below the heading of an email permission for one account on this computer.":
        "Send email from this account",
    SendEmailFromTo { from: Name, to: Name } = "send_email_from_to", LABEL,
        "On the Permissions page: sending email from this account to this address is allowed on several computers.":
        format!("Send email from {from} to {to}"),
    SendEmailFromToAnyone { from: Name } = "send_email_from_to_anyone", LABEL,
        "On the Permissions page: sending email from this account to anyone is allowed on several computers.":
        format!("Send email from {from} to anyone"),
    SendEmailFromToDomain { from: Name, domain: Name } = "send_email_from_to_domain", LABEL,
        "On the Permissions page: sending email from this account to anyone at this domain is allowed on several computers.":
        format!("Send email from {from} to anyone at {domain}"),
    SendEmailInMail = "send_email_in_mail", LABEL,
        "A row to pick when an ability is switched on: it may send emails with Apple Mail.":
        "Send emails with Mail",
    SendEmailWithAppleMail = "send_email_with_apple_mail", TITLE,
        "The title of the card that shows a whole email before it is sent.":
        "Send email with Apple Mail",
    ShowsYourOwnNetwork = "shows_your_own_network", SENTENCE,
        "A page on the internet also shows something from the person's own network, such as the page of a router.":
        "This page also shows content from your own network. If you allow it, the Fonso sees that, too.",
    SignInPage = "sign_in_page", LABEL,
        "In front of the address where the person will type their password.":
        "Sign-in page",
    SignatureHasChanged = "signature_has_changed", SENTENCE,
        "The warning that an app is no longer signed as it was when the person approved it, so somebody could have replaced it.":
        "This app's digital signature has changed since you allowed it. It may not be the same app any more.",
    Site = "site", LABEL,
        "In front of the address of the website on the card about the person's own Chrome.":
        "Site",
    SiteCanSaveByItself = "site_can_save_by_itself", SENTENCE,
        "The limit binds the Fonso and not the website: a site can save something as soon as somebody types.":
        "A site can save changes when the Fonso clicks or types. These limits apply to the Fonso's actions, not to how the site responds.",
    SiteWithSubdomainsInBrowser { site: Name, browser: WhichBrowser } = "site_with_subdomains_in_browser", SENTENCE,
        "On the Permissions page: this site and its subdomains count, in the Fonso's own browser or the person's Chrome.":
        format!("{site} and its subdomains, in {}.", browser.in_permission()),
    SiteWithoutSubdomainsInBrowser { site: Name, browser: WhichBrowser } = "site_without_subdomains_in_browser", SENTENCE,
        "On the Permissions page: this site counts without its subdomains, in the Fonso's own browser or the person's Chrome.":
        format!("{site} without its subdomains, in {}.", browser.in_permission()),
    SitesAre { sites: Names } = "sites_are", SENTENCE,
        "Below an answer whose button has no room for them: the sites that only count exactly.":
        format!("Sites without their subdomains: {sites}"),
    SitesItMayOpen = "sites_it_may_open", LABEL,
        "Above the list of websites to pick from when an ability is switched on.":
        "Sites it may open",
    Storage = "storage", LABEL,
        "In front of the place where a saved login is kept.":
        "Storage",
    SubdomainsOnlyOverHttps = "subdomains_only_over_https", SENTENCE,
        "The same if the answer also names sites without their subdomains, for which it does not hold.":
        "Entries that include subdomains: only over HTTPS on the standard port (443).",
    SwitchesAccessibilityOn = "switches_accessibility_on", SENTENCE,
        "Linux only: a yes also changes this setting of the desktop, because apps can't be read without it.":
        "This also switches on your desktop's accessibility support. Without it, Fonsos can't see your apps.",
    TerminalRunsCommands { fonso: Option<Fonso> } = "terminal_runs_commands", SENTENCE,
        "The warning on a terminal or whole-computer card. It always refers to the Fonso asking for access, even if its name is missing.":
        format!(
            "In a terminal, {} can run any command as you.",
            fonso.as_ref().map_or("this Fonso", |fonso| &fonso.name)
        ),
    TheAbility { ability: Ability } = "the_ability", VALUE,
        "What the card is about, where another card has the name of an app. The name stands alone.":
        ability.to_string(),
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
        "Move your mouse or press a key.",
    Unknown = "unknown", VALUE,
        "Beside Publisher or App, if the computer can't tell who published an app or which one it is.":
        "unknown",
    UseAppForAWhile { app: Option<Name>, time: Duration } = "use_app_for_a_while", BUTTON,
        "The answer that lets a Fonso use this app for the given time. The name can be missing.":
        format!("Allow {} for {}", app_name(app), minutes(time)),
    UseComputerForAWhile { time: Duration } = "use_computer_for_a_while", BUTTON,
        "The answer that lets a Fonso use every app, the mouse and the keyboard for the given time.":
        format!("Allow the whole computer for {}", minutes(time)),
    UseThemHere = "use_them_here", BUTTON,
        "The answer that says that the moved folder of the Fonso browser is the right one.":
        "Use them here",
    Warning = "warning", LABEL,
        "In front of what the person should know before they allow a website.":
        "Warning",
    WebsitePermission { site: Name, reach: SiteReach, access: PermissionAccess } = "website_permission", LABEL,
        "On the Permissions page: the heading of a row for one site, with or without its subdomains, and the level of access.":
        match reach {
            SiteReach::Exact => format!("{site}: {}", access.name()),
            SiteReach::WithSubdomains => format!("{site} and its subdomains: {}", access.name()),
        },
    WhatAccessCovers { access: SiteAccess } = "what_access_covers", SENTENCE,
        "What a Fonso can do on a website with this kind of access.":
        access.covers(),
    WholeComputer = "whole_computer", LABEL,
        "On the Permissions page: the heading of a permission that covers the whole computer.":
        "Whole computer",
    WholeComputerWithMouse = "whole_computer_with_mouse", LABEL,
        "On the Permissions page: a permission for the whole computer includes the person's mouse and keyboard.":
        "The whole computer, including your mouse and keyboard",
    Why = "why", LABEL,
        "In front of the reason why the Fonso browser doesn't open.":
        "Why",
    WritingInAppleMail = "writing_in_apple_mail", LABEL,
        "Above what an ability may do in Apple Mail when it is switched on.":
        "Writing in Apple Mail",
    YourChrome = "your_chrome", LABEL,
        "On the Permissions page: after the heading of a website permission in the person's own Chrome.":
        "Your Chrome",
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

#[cfg(any(test, permission_fixtures))]
#[cfg_attr(
    not(test),
    allow(dead_code, unused_imports, reason = "only the tests here use the rest")
)]
mod tests;

#[cfg(any(test, permission_fixtures))]
pub use tests::assert_words_cover;
