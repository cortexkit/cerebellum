//! The complete text of the card that asks the person about one change.
//!
//! It is drawn from the facts the helper read and from the expected result that
//! the saved item is compared with afterwards, never from the request. So the
//! person approves exactly what counts as done.
//!
//! Text from the person's data stands in quotation marks, and its line breaks
//! are indented. No line of the card can therefore come from an item's notes.

use std::{cell::Cell, collections::BTreeMap, fmt::Write};

use cerebellum_ability::{
    changes::{
        target::{ContactLocation, Destination, Sharing, SharingBinding, TargetDetails},
        Ability, Change, Operation,
    },
    helper_server::pim_changes::{
        Address, Alert, AlertProximity, CompletionDate, ContactValues, EventTiming, EventValues,
        ExpectedResult, InspectedSubject, Inspection, ItemValues, LabeledValue, ReminderDue,
        ReminderValues, Text, WholeSecondMs,
    },
    label::clean_label,
    time::{NaiveDate, SourceTimeZone},
};
use cerebellum_permissions::consent_card::{
    words::{ChangeItem, UnchangedItem},
    Phrase,
};

#[cfg(all(notes_reviewed, organizer_changes_reviewed))]
mod notes;
// Only the card for a change to a note uses it.
#[cfg(all(
    target_os = "macos",
    not(all(notes_reviewed, organizer_changes_reviewed))
))]
use unicode_segmentation as _;
#[cfg(any(test, ability_fixtures))]
pub(crate) mod for_tests;
#[cfg(test)]
mod tests;

/// The most the Approvals service shows in full.
const MAX_BYTES: usize = 81_920;

const UNTITLED: &str = "Untitled";
const DONE: &str = "Done";

pub(crate) enum PreviewError {
    /// The text is never cut, so this change can't be shown.
    TooLarge,
    /// Something the card has to state is unknown.
    Unknown,
}

type Shown<T> = Result<T, PreviewError>;

pub(crate) struct RenderedPreview {
    pub(crate) text: String,
    pub(crate) notes: Vec<Phrase>,
}

impl RenderedPreview {
    /// Only add this paragraph after discovering that Approvals can check the
    /// person's presence for the standing approval choice.
    pub(crate) fn with_standing_approval(&mut self, paragraph: Phrase) -> Option<()> {
        self.text.push_str("\n\n");
        self.text.push_str(&paragraph.english());
        self.notes.push(paragraph);
        (self.text.len() <= MAX_BYTES).then_some(())
    }
}

fn push_note(sections: &mut Vec<String>, notes: &mut Vec<Phrase>, phrase: Phrase) {
    sections.push(phrase.english());
    notes.push(phrase);
}

fn within_limit(text: String) -> Option<String> {
    (text.len() <= MAX_BYTES).then_some(text)
}

pub(crate) struct Preview<'a> {
    pub(crate) change: &'a Change,
    pub(crate) inspection: &'a Inspection,
    pub(crate) expected: &'a ExpectedResult,
    /// Every place the validated change affects.
    pub(crate) sharing: &'a SharingBinding,
    pub(crate) computer: Option<&'a str>,
    /// The computer's own time zone. The card names it if it shows a time,
    /// because the person may read it on a device in another zone.
    pub(crate) zone: Option<SourceTimeZone>,
    /// Set while the text is written. Starts false.
    pub(crate) shows_a_time: Cell<bool>,
}

/// A place that the change affects, and who else sees it.
struct Affected {
    kind: &'static str,
    name: String,
    seen: &'static str,
}

/// One thing the card says about an item.
struct Field {
    label: &'static str,
    value: Value,
}

#[derive(PartialEq)]
enum Value {
    None,
    One(String),
    List(Vec<String>),
}

impl Field {
    fn new(label: &'static str, value: Value) -> Self {
        Self { label, value }
    }

    fn text(label: &'static str, text: &Text) -> Self {
        Self::new(label, Value::text(text))
    }

    fn list(label: &'static str, entries: Vec<String>) -> Self {
        Self::new(label, Value::list(entries))
    }
}

impl Value {
    fn text(text: &Text) -> Self {
        if text.as_str().is_empty() {
            Self::None
        } else {
            Self::One(quoted(text.as_str()))
        }
    }

    fn list(entries: Vec<String>) -> Self {
        if entries.is_empty() {
            Self::None
        } else {
            Self::List(entries)
        }
    }

    fn after(&self, label: &str) -> String {
        match self {
            Self::None => format!("{label}: none"),
            Self::One(value) => format!("{label}: {value}"),
            Self::List(entries) => format!("{label}:\n- {}", entries.join("\n- ")),
        }
    }
}

impl Preview<'_> {
    pub(crate) fn render(&self) -> Shown<RenderedPreview> {
        let item = item_kind(self.change.ability())?;
        let item_noun = item.noun();
        let place = &self.inspection.place;
        let affected = self.affected()?;
        let seen = match affected.as_slice() {
            [only] => only.seen,
            // Each place then says it in the list at the end.
            _ => "",
        };
        let mut head = vec![
            self.computer.and_then(clean_label).map_or_else(
                || "Computer: this computer".into(),
                |name| format!("Computer: {}", quoted(&name)),
            ),
            format!(
                "{}: {}{seen}",
                capitalized(self.place_kind()?),
                place_name(&place.name, Some(&place.account))
            ),
        ];
        let before = match &self.inspection.subject {
            InspectedSubject::Existing { before, .. } => Some(before.as_ref()),
            InspectedSubject::Create { .. } => None,
        };
        let after = match self.expected {
            ExpectedResult::Present { values } => Some(values.as_ref()),
            ExpectedResult::Deleted => None,
        };
        #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
        if self.change.ability() == Ability::Notes {
            return self.notes_text(head, before, after);
        }
        let mut body = Vec::new();
        let mut notes = Vec::new();
        match (before, after) {
            (Some(before), Some(after)) => {
                head.extend(self.identity(before, after)?);
                body = self.differences(before, after, &mut notes)?;
                if body.is_empty() && !(self.title_says_done() && before != after) {
                    let item = match item {
                        ChangeItem::Reminder => UnchangedItem::Reminder,
                        ChangeItem::Event => UnchangedItem::Event,
                        ChangeItem::Contact => UnchangedItem::Contact,
                        ChangeItem::Note => return Err(PreviewError::Unknown),
                    };
                    push_note(
                        &mut body,
                        &mut notes,
                        Phrase::NothingWouldBeDifferent { item },
                    );
                }
                invitees(before, true, &mut body, &mut notes);
            }
            (None, Some(item)) => {
                body.push(self.whole(item, item_noun)?);
                if matches!(item, ItemValues::Reminder(new) if new.due != ReminderDue::None) {
                    push_note(&mut body, &mut notes, Phrase::NoAlertForDueTime);
                }
            }
            (Some(before), None) => {
                body.push(self.whole(before, item_noun)?);
                invitees(before, false, &mut body, &mut notes);
                if let ItemValues::Contact(_) = before {
                    push_note(&mut body, &mut notes, Phrase::ContactLeavesEveryGroup);
                }
                push_note(&mut body, &mut notes, Phrase::ChangeCannotBeUndone { item });
            }
            (None, None) => return Err(PreviewError::Unknown),
        }

        let mut sections = vec![head.join("\n")];
        sections.extend(body);
        if affected.len() > 1 {
            let places = affected
                .iter()
                .map(|place| format!("- The {} {}{}", place.kind, place.name, place.seen));
            let lines: Vec<_> = ["This affects:".to_owned()]
                .into_iter()
                .chain(places)
                .collect();
            sections.push(lines.join("\n"));
        }
        if let (true, Some(zone)) = (self.shows_a_time.get(), self.zone) {
            sections.push(format!("Time zone: {}", zone.name().replace('_', " ")));
        }
        finish(sections, notes)
    }

    /// The item as it is now, so that the person knows which one it is. Its
    /// time is left out if the change moves it, because that says both times.
    fn identity(&self, before: &ItemValues, after: &ItemValues) -> Shown<Vec<String>> {
        Ok(match (before, after) {
            (ItemValues::Reminder(before), ItemValues::Reminder(after)) => {
                let mut lines = vec![Value::text(&before.title).after("Reminder")];
                let due = self.due(&before.due)?;
                if due != Value::None && due == self.due(&after.due)? {
                    lines.push(due.after("Due"));
                }
                lines
            }
            (ItemValues::Event(before), ItemValues::Event(after)) => {
                let mut lines = vec![Value::text(&before.title).after("Event")];
                let time = self.span(&before.span)?;
                if time == self.span(&after.span)? {
                    lines.push(format!("Time: {time}"));
                }
                lines
            }
            (ItemValues::Contact(before), _) => {
                vec![Value::text(&contact_name(before)).after("Contact")]
            }
            _ => return Err(PreviewError::Unknown),
        })
    }

    /// Everything the item has. What it doesn't have isn't mentioned.
    fn whole(&self, item: &ItemValues, item_noun: &str) -> Shown<String> {
        let lines: Vec<_> = self
            .fields(item)?
            .iter()
            .filter(|field| field.value != Value::None)
            .map(|field| field.value.after(field.label))
            .collect();
        Ok(if lines.is_empty() {
            format!("The {item_noun} is empty.")
        } else {
            lines.join("\n")
        })
    }

    /// Whether the change only marks a reminder, as the title of the card says.
    fn title_says_done(&self) -> bool {
        matches!(
            self.change.operation(),
            Operation::RemindersComplete | Operation::RemindersReopen
        )
    }

    /// Each changed field before and after, with what else the change does to it.
    fn differences(
        &self,
        before: &ItemValues,
        after: &ItemValues,
        notes: &mut Vec<Phrase>,
    ) -> Shown<Vec<String>> {
        let mut sections = Vec::new();
        for (old, new) in self.fields(before)?.iter().zip(&self.fields(after)?) {
            if old.value == new.value || (old.label == DONE && self.title_says_done()) {
                continue;
            }
            match (before, after) {
                (ItemValues::Reminder(before), ItemValues::Reminder(after))
                    if old.label == "Due" =>
                {
                    sections.push(difference(old.label, &old.value, &new.value));
                    sections.extend(self.moved_alerts(before, after)?);
                }
                // Moving the due time already says what happens to the alerts.
                (ItemValues::Reminder(before), ItemValues::Reminder(after))
                    if old.label == "Alerts" && before.due != after.due => {}
                _ => sections.push(difference(old.label, &old.value, &new.value)),
            }
        }
        if let (ItemValues::Event(before), ItemValues::Event(after)) = (before, after) {
            if before.map_place && !after.map_place {
                push_note(&mut sections, notes, Phrase::MapPlaceRemoved);
            }
        }
        Ok(sections)
    }

    /// An alert at exactly the old due time moves or goes with it. The helper
    /// counts them, because times rounded to seconds can't tell them apart from
    /// one shortly after.
    fn moved_alerts(&self, before: &ReminderValues, after: &ReminderValues) -> Shown<Vec<String>> {
        let mut at_due = before.alerts_at_due;
        let (moving, staying): (Vec<_>, Vec<_>) = before.alerts.iter().partition(|alert| {
            let moves = at_due > 0
                && matches!((alert, &before.due),
                    (Alert::Absolute { at_ms }, ReminderDue::Instant { due_ms }) if at_ms == due_ms);
            at_due -= usize::from(moves);
            moves
        });
        let mut result: Vec<_> = after.alerts.iter().collect();
        for alert in &staying {
            let at = result
                .iter()
                .position(|kept| kept == alert)
                .ok_or(PreviewError::Unknown)?;
            result.remove(at);
        }
        let mut sections = Vec::new();
        if !moving.is_empty() || !result.is_empty() {
            sections.push(difference(
                "Alerts at the old due time",
                &Value::list(self.alerts(moving)?),
                &Value::list(self.alerts(result)?),
            ));
        }
        if !staying.is_empty() {
            sections.push(Value::list(self.alerts(staying)?).after("Other alerts, which stay"));
        }
        Ok(sections)
    }

    /// Always the same fields in the same order for one kind of item, so that
    /// two states of an item can be compared one field after the other.
    fn fields(&self, item: &ItemValues) -> Shown<Vec<Field>> {
        Ok(match item {
            ItemValues::Reminder(item) => vec![
                Field::text("Title", &item.title),
                Field::text("Notes", &item.notes),
                Field::new("Due", self.due(&item.due)?),
                Field::list("Alerts", self.alerts(&item.alerts)?),
                Field::new(DONE, self.done(item)?),
            ],
            ItemValues::Event(item) => vec![
                Field::text("Title", &item.title),
                Field::new("Time", Value::One(self.span(&item.span)?)),
                Field::text("Location", &item.location),
                Field::text("Notes", &item.notes),
                Field::list("Invitees", invitee_names(item)),
                Field::list("Alerts", self.alerts(&item.alerts)?),
            ],
            ItemValues::Contact(item) => contact_fields(item),
            #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
            ItemValues::Note(_) => return Err(PreviewError::Unknown),
        })
    }

    fn done(&self, item: &ReminderValues) -> Shown<Value> {
        Ok(match (item.done, &item.completion) {
            (false, _) => Value::None,
            (true, CompletionDate::At { completed_ms }) => {
                Value::One(format!("yes, since {}", self.moment(*completed_ms)?))
            }
            (true, CompletionDate::None | CompletionDate::AssignedBySave) => {
                Value::One("yes".into())
            }
        })
    }

    fn due(&self, due: &ReminderDue) -> Shown<Value> {
        Ok(match due {
            ReminderDue::None => Value::None,
            ReminderDue::Instant { due_ms } => Value::One(self.moment(*due_ms)?.to_string()),
            ReminderDue::Date { date } => Value::One(format!("{} (no time)", day(parsed(date)?))),
            ReminderDue::Floating {
                date,
                hour,
                minute,
                second,
            } => {
                let clock = clock(format!("{hour:02}:{minute:02}:{second:02}"));
                let day = day(parsed(date)?);
                Value::One(format!("{day}, {clock} (no time zone)"))
            }
        })
    }

    fn span(&self, span: &EventTiming) -> Shown<String> {
        Ok(match span {
            EventTiming::Timed { start_ms, end_ms } => {
                let (start, end) = (self.moment(*start_ms)?, self.moment(*end_ms)?);
                if start.day == end.day {
                    format!("{start} to {}", end.time)
                } else {
                    format!("{start} to {end}")
                }
            }
            EventTiming::AllDay {
                start_date,
                end_date,
            } => {
                let start = parsed(start_date)?;
                // The end is the day after the last one. People count the last.
                let last = parsed(end_date)?
                    .pred_opt()
                    .filter(|last| *last >= start)
                    .ok_or(PreviewError::Unknown)?;
                if start == last {
                    format!("{}, all day", day(start))
                } else {
                    format!("{} until the end of {}, all day", day(start), day(last))
                }
            }
        })
    }

    fn alerts<'a>(&self, alerts: impl IntoIterator<Item = &'a Alert>) -> Shown<Vec<String>> {
        alerts
            .into_iter()
            .map(|alert| {
                Ok(match alert {
                    Alert::Absolute { at_ms } => self.moment(*at_ms)?.to_string(),
                    Alert::Relative { offset_ms } => relative(*offset_ms),
                    Alert::Location { place, proximity } => {
                        let place = quoted(place.as_str());
                        match proximity {
                            AlertProximity::Enter => format!("on arriving at {place}"),
                            AlertProximity::Leave => format!("on leaving {place}"),
                        }
                    }
                })
            })
            .collect()
    }

    fn moment(&self, at: WholeSecondMs) -> Shown<Moment> {
        let zone = self.zone.ok_or(PreviewError::Unknown)?;
        let local = zone
            .local_datetime_at_ms(at.get())
            .map_err(|_| PreviewError::Unknown)?;
        self.shows_a_time.set(true);
        let mut time = clock(local.format("%H:%M:%S").to_string());
        // Without this, two different times would look the same.
        if zone.happens_twice(local) {
            let offset = local.and_utc().timestamp() - at.get().div_euclid(1000);
            let (sign, size) = (if offset < 0 { '-' } else { '+' }, offset.abs());
            let (hours, minutes, seconds) = (size / 3600, size / 60 % 60, size % 60);
            let offset = clock(format!("{hours:02}:{minutes:02}:{seconds:02}"));
            let _ = write!(time, " (UTC{sign}{offset})");
        }
        Ok(Moment {
            day: day(local.date()),
            time,
        })
    }

    fn location(&self) -> Option<&ContactLocation> {
        match &self.inspection.subject {
            InspectedSubject::Existing { fresh, .. } => match &fresh.details {
                TargetDetails::Contacts(facts) => facts.location.as_ref(),
                _ => None,
            },
            InspectedSubject::Create {
                destination: Destination::Contacts { projected, .. },
            } => projected.as_ref(),
            InspectedSubject::Create { .. } => None,
        }
    }

    fn place_kind(&self) -> Shown<&'static str> {
        Ok(match self.change.ability() {
            Ability::Reminders => "list",
            Ability::Calendar => "calendar",
            Ability::Contacts => {
                let location = self.location().ok_or(PreviewError::Unknown)?;
                if location.owning_account == self.change.place() {
                    "account"
                } else {
                    "group"
                }
            }
            Ability::Notes if cfg!(all(notes_reviewed, organizer_changes_reviewed)) => "folder",
            Ability::Notes => return Err(PreviewError::Unknown),
        })
    }

    /// Every place the change affects. For a contact that is its account and all
    /// its groups, also when the request names only one of them.
    fn affected(&self) -> Shown<Vec<Affected>> {
        let place = &self.inspection.place;
        let requested = self.change.place();
        let mut groups = BTreeMap::new();
        for group in &self.inspection.other_groups {
            if group.id == requested || groups.insert(group.id.as_str(), &group.name).is_some() {
                return Err(PreviewError::Unknown);
            }
        }
        let mut affected = Vec::new();
        if self.change.ability() == Ability::Contacts {
            let location = self.location().ok_or(PreviewError::Unknown)?;
            let owner = location.owning_account.as_str();
            let account = if owner == requested {
                &place.name
            } else {
                &place.account
            };
            affected.push((owner, "account", place_name(account, None)));
            for member in &location.memberships {
                let id = member.id.as_str();
                let name = if id == requested {
                    &place.name
                } else {
                    // Without its name the card would leave the group out.
                    groups.remove(id).ok_or(PreviewError::Unknown)?
                };
                affected.push((id, "group", place_name(name, None)));
            }
        } else {
            let name = place_name(&place.name, Some(&place.account));
            affected.push((requested, self.place_kind()?, name));
        }
        if !groups.is_empty()
            || affected.len() != self.sharing.len()
            || !affected.iter().any(|(id, ..)| *id == requested)
        {
            return Err(PreviewError::Unknown);
        }
        affected
            .into_iter()
            .map(|(id, kind, name)| {
                let seen = match self.sharing.get(id).ok_or(PreviewError::Unknown)? {
                    Sharing::VerifiedShared(_) => ", shared with others",
                    Sharing::Unknown => ", may be shared with others",
                    Sharing::VerifiedPrivate(_) => "",
                };
                Ok(Affected { kind, name, seen })
            })
            .collect()
    }
}

fn finish(sections: Vec<String>, notes: Vec<Phrase>) -> Shown<RenderedPreview> {
    let text = within_limit(sections.join("\n\n")).ok_or(PreviewError::TooLarge)?;
    Ok(RenderedPreview { text, notes })
}

fn item_kind(ability: Ability) -> Shown<ChangeItem> {
    Ok(match ability {
        Ability::Reminders => ChangeItem::Reminder,
        Ability::Calendar => ChangeItem::Event,
        Ability::Contacts => ChangeItem::Contact,
        Ability::Notes if cfg!(all(notes_reviewed, organizer_changes_reviewed)) => ChangeItem::Note,
        Ability::Notes => return Err(PreviewError::Unknown),
    })
}

fn difference(label: &str, before: &Value, after: &Value) -> String {
    format!(
        "{label}\n{}\n{}",
        before.after("Before"),
        after.after("After")
    )
}

/// The names are part of a whole event already, but not of an edited one.
fn invitees(
    item: &ItemValues,
    with_names: bool,
    sections: &mut Vec<String>,
    notes: &mut Vec<Phrase>,
) {
    let ItemValues::Event(event) = item else {
        return;
    };
    if event.invitees.is_empty() {
        return;
    }
    if with_names {
        sections.push(Value::list(invitee_names(event)).after("Invitees"));
    }
    push_note(sections, notes, Phrase::InviteesMayBeNotified);
}

fn invitee_names(event: &EventValues) -> Vec<String> {
    event
        .invitees
        .iter()
        .map(|person| {
            // The calendar stores an email address as a link.
            let address = person.address.as_str();
            let address = address.strip_prefix("mailto:").unwrap_or(address);
            match (person.name.as_str(), address) {
                ("", address) => quoted(address),
                (name, "") => quoted(name),
                (name, address) => format!("{} ({})", quoted(name), quoted(address)),
            }
        })
        .collect()
}

fn contact_name(contact: &ContactValues) -> Text {
    let parts = [
        &contact.name_prefix,
        &contact.given_name,
        &contact.middle_name,
        &contact.family_name,
        &contact.name_suffix,
    ];
    let name: Vec<_> = parts
        .iter()
        .map(|part| part.as_str().trim())
        .filter(|part| !part.is_empty())
        .collect();
    if name.is_empty() {
        contact.organization.clone()
    } else {
        Text::new(Some(&name.join(" ")))
    }
}

fn contact_fields(item: &ContactValues) -> Vec<Field> {
    vec![
        Field::text("Prefix", &item.name_prefix),
        Field::text("First name", &item.given_name),
        Field::text("Middle name", &item.middle_name),
        Field::text("Last name", &item.family_name),
        Field::text("Previous last name", &item.previous_family_name),
        Field::text("Suffix", &item.name_suffix),
        Field::text("Nickname", &item.nickname),
        Field::text("Phonetic first name", &item.phonetic_given_name),
        Field::text("Phonetic middle name", &item.phonetic_middle_name),
        Field::text("Phonetic last name", &item.phonetic_family_name),
        Field::text("Organization", &item.organization),
        Field::text("Phonetic organization", &item.phonetic_organization),
        Field::list("Phones", labeled(&item.phones)),
        Field::list("Emails", labeled(&item.emails)),
        Field::list(
            "Postal addresses",
            sorted(item.addresses.iter().map(address)),
        ),
    ]
}

/// The order of a contact's entries isn't part of the result, so it must not
/// look like a change.
fn sorted(entries: impl Iterator<Item = String>) -> Vec<String> {
    let mut entries: Vec<_> = entries.collect();
    entries.sort();
    entries
}

fn labeled(values: &[LabeledValue]) -> Vec<String> {
    sorted(
        values
            .iter()
            .map(|entry| format!("{}{}", label(&entry.label), quoted(entry.value.as_str()))),
    )
}

/// Contacts writes its own labels as `_$!<Home>!$_`. Only a label that somebody
/// typed gets quotation marks, so replacing one kind by the other is visible.
fn label(label: &Text) -> String {
    let label = label.as_str();
    let own = label
        .strip_prefix("_$!<")
        .and_then(|rest| rest.strip_suffix(">!$_"))
        .filter(|name| !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric()));
    match own {
        Some(name) => format!("{name}: "),
        None if label.is_empty() => String::new(),
        None => format!("{}: ", quoted(label)),
    }
}

fn address(address: &Address) -> String {
    let mut text = label(&address.label);
    for (name, part) in [
        ("street", &address.street),
        ("district", &address.sub_locality),
        ("city", &address.city),
        ("county", &address.sub_administrative_area),
        ("region", &address.region),
        ("postal code", &address.postal_code),
    ] {
        if !part.as_str().is_empty() {
            let _ = write!(text, "{name} {}, ", quoted(part.as_str()));
        }
    }
    // Always stated, so that an address edit shows it before and after.
    match address.country.as_str() {
        "" => text.push_str("no country"),
        country => {
            let _ = write!(text, "country {}", quoted(country));
        }
    }
    if !address.country_code.as_str().is_empty() {
        let _ = write!(text, " ({})", quoted(address.country_code.as_str()));
    }
    text
}

fn place_name(name: &Text, account: Option<&Text>) -> String {
    let name = clean_label(name.as_str()).unwrap_or_else(|| UNTITLED.into());
    let account = account.and_then(|account| clean_label(account.as_str()));
    match account {
        Some(account) => format!("{} ({})", quoted(&name), quoted(&account)),
        None => quoted(&name),
    }
}

/// `text` in quotation marks. Characters that would end a line without the
/// indent, or turn the direction of the words around them, are spelled out.
fn quoted(text: &str) -> String {
    let mut shown = String::with_capacity(text.len() + 6);
    shown.push('“');
    for c in text.chars() {
        match c {
            '\n' => shown.push_str("\n    "),
            '\t' => shown.push(c),
            '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {
                let _ = write!(shown, "[U+{:04X}]", u32::from(c));
            }
            c if c.is_control() => {
                let _ = write!(shown, "[U+{:04X}]", u32::from(c));
            }
            c => shown.push(c),
        }
    }
    shown.push('”');
    shown
}

fn capitalized(word: &str) -> String {
    let (first, rest) = word.split_at(1);
    first.to_ascii_uppercase() + rest
}

struct Moment {
    day: String,
    time: String,
}

impl std::fmt::Display for Moment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}, {}", self.day, self.time)
    }
}

fn parsed(date: &str) -> Shown<NaiveDate> {
    date.parse().map_err(|_| PreviewError::Unknown)
}

fn day(date: NaiveDate) -> String {
    date.format("%a %-d %b %Y").to_string()
}

/// `HH:MM:SS` without seconds that are zero.
fn clock(time: String) -> String {
    match time.strip_suffix(":00") {
        Some(short) => short.to_owned(),
        None => time,
    }
}

fn relative(offset: WholeSecondMs) -> String {
    let seconds = offset.get() / 1000;
    if seconds == 0 {
        return "at its time".into();
    }
    let mut left = seconds.unsigned_abs();
    let mut parts = Vec::new();
    for (unit, size) in [
        ("day", 86_400),
        ("hour", 3600),
        ("minute", 60),
        ("second", 1),
    ] {
        let count = left / size;
        left %= size;
        if count > 0 {
            let plural = if count == 1 { "" } else { "s" };
            parts.push(format!("{count} {unit}{plural}"));
        }
    }
    let side = if seconds < 0 { "before" } else { "after" };
    format!("{} {side}", parts.join(" "))
}
