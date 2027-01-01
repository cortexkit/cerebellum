//! What a Fonso is told about a change to Calendar, Reminders or Contacts: that
//! it was saved, that nobody can tell, or why nothing was changed. All texts
//! are fixed, so nothing from the request, the item or the place is in them.
//! The owner still has to approve the wording before a release, so it can change.

use cerebellum_ability::changes::{Operation, Refuse};
use serde_json::{json, Map, Value};

use crate::{ability_helper::change_turn::ApplyOutcome, ability_use::host_command::Outcome};

#[cfg(any(test, ability_fixtures))]
pub(crate) mod for_tests;
#[cfg(test)]
mod tests;

/// What became of a standing approval that the person gave with their answer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StandingApproval {
    /// The person gave none, or it was saved as they were told.
    AsAnswered,
    NotSaved,
    /// It may have been saved.
    Unconfirmed,
}

/// A fixed code, and a fixed text for most codes. Nothing was changed.
#[derive(Debug, Eq, PartialEq)]
pub struct Refusal {
    code: &'static str,
    /// The person also gave a standing approval. It is saved only once the
    /// change is made.
    approval_lost: bool,
}

impl Refusal {
    pub(crate) const fn new(code: &'static str) -> Self {
        Self {
            code,
            approval_lost: false,
        }
    }

    /// The same refusal after an answer that included a standing approval.
    pub(super) fn with_lost_approval(self) -> Self {
        Self {
            approval_lost: true,
            ..self
        }
    }

    pub(crate) fn code(&self) -> &'static str {
        self.code
    }

    pub(crate) fn reply(&self) -> Value {
        let mut reply = json!({"outcome": self.code});
        if let Some(message) = refusal_text(self.code, self.approval_lost) {
            reply["message"] = json!(message);
        }
        if self.code == "consent_unavailable" {
            reply["retryable"] = json!(true);
        }
        reply
    }
}

fn refusal_text(code: &str, approval_lost: bool) -> Option<String> {
    let text = message(code).map(str::to_owned);
    #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
    let text = text.or_else(|| {
        let remedy = match code {
            "screen_locked" => cerebellum_desktop::computer_capability::screen_locked_reply()
                ["remedy"]
                .as_str()
                .map(str::to_owned),
            "accessibility_permission_unavailable" => {
                Some(cerebellum_desktop::computer_capability::permissions::missing_control_remedy())
            }
            "permission_missing" => Some(
                cerebellum_permissions::ability_grants::card_text::NOTES_PERMISSION_REMEDY.into(),
            ),
            _ => None,
        }?;
        Some(format!("Nothing was changed. {remedy}"))
    });
    if !approval_lost {
        return text;
    }
    // The codes shared with Apple Mail have no text of their own. Once there is
    // a text it replaces the words made from the code, so it says why too.
    let text = text.as_deref().unwrap_or(match code {
        "expired" => "Nothing was changed. The time for this call ran out.",
        "withdrawn" => "Nothing was changed. The permission for it ended.",
        "cancelled" => "Nothing was changed. The call was stopped.",
        _ => "Nothing was changed. Something went wrong before the change was made.",
    });
    Some(format!("{text}{APPROVAL_NOT_SAVED}"))
}

/// The person already allowed what a change needs, so asking them again would be
/// wrong: say what happens next instead.
pub(crate) fn say_restart(reply: &mut Value, sentence: &str) {
    let lost = reply["message"]
        .as_str()
        .is_some_and(|text| text.ends_with(APPROVAL_NOT_SAVED));
    let lost = if lost { APPROVAL_NOT_SAVED } else { "" };
    reply["message"] = json!(format!("Nothing was changed. {sentence}{lost}"));
}

/// `None` for the codes that Apple Mail also answers with. They mean the same
/// here and look the same.
fn message(code: &str) -> Option<&'static str> {
    Some(match code {
        "writes_not_allowed" => {
            "Nothing was changed. The person doesn't allow you to make changes with this ability. Don't try again. If they want this change, tell them to allow changes for this ability in your settings in Alfonso."
        }
        "changes_unavailable" => {
            "Nothing was changed. This computer can't confirm now what the person allows you to change. Don't try again. Tell the person, who can check this ability in your settings in Alfonso."
        }
        "call_key_required" => {
            "Nothing was changed. The program that made this call gave it no call key, and without one a change could run twice. Changes aren't possible this way, so don't try again. Tell the person."
        }
        "read_required" => {
            "Nothing was changed. You haven't read this item in this place with this `revision` since changes were turned on. Read it first, then pass the `id` and `revision` from that reply. An item that comes back without a `revision` can't be changed here."
        }
        "read_incomplete" => {
            "Nothing was changed. Part of this item was cut when you read it. Read this one item with the ability's `get` operation, then try again with the `revision` from that reply. If its `truncated` list isn't empty there either, the item can't be changed here: the person has to change it in the app."
        }
        "item_changed" => {
            "Nothing was changed. The item or its place is no longer as it was when this change was checked. Read the item again, or list the places again if you're creating one. Then try again with what you read now."
        }
        "item_not_found" => {
            "Nothing was changed. This place has no such item. It may have been deleted or moved. List the items again and use an `id` from that reply."
        }
        "item_unverifiable" => {
            "Nothing was changed. Something that has to be known before this change couldn't be read, for example who is invited to the event. It can't be made here: the person has to make it in the app."
        }
        "place_unavailable" => {
            "Nothing was changed. This place can't be used for changes. Either the person didn't pick it for you, or it can only be read, or it can't be told apart from another one. Don't try again."
        }
        "item_recurring" => {
            "Nothing was changed. This item repeats, and repeating items can't be changed here: the person has to change it in the app."
        }
        "not_organizer" => {
            "Nothing was changed. Someone else organizes this event, or it isn't known who does. It can't be changed here: the person has to change it in the app."
        }
        "kind_mismatch" => {
            "Nothing was changed. Either the new time is of another kind than the item's own, such as a clock time for an all-day event, or this is a birthday or an event from a subscribed calendar. This can't be changed here: the person has to change it in the app."
        }
        "contact_out_of_scope" => {
            "Nothing was changed. This contact is also in a group that the person didn't pick for you, or is linked to a contact outside your groups, or that couldn't be checked. It can't be changed here: the person has to change it in the app."
        }
        "content_would_be_lost" => {
            "Nothing was changed. The change would lose something: part of a postal address that can't be kept here, or the contact's only name. The person has to change it in the app."
        }
        "preview_too_large" => {
            "Nothing was changed. The change is too large to show to the person in full, or to save in one step. Make a smaller change, for example with shorter notes."
        }
        "approval_changed" => {
            "Nothing was changed. The standing approvals for changes became different while the person was being asked, so the answer doesn't count. Call again."
        }
        "helper_unavailable" => {
            "Nothing was changed. The part of Browser and Computer Use that opens this app's data didn't answer, or hasn't finished an earlier change. You can try again in a few seconds. If it fails again, tell the person."
        }
        "not_saved" => {
            "Nothing was changed. The app's data store refused to save this change. Don't try the same change again."
        }
        "text_not_found" => {
            "Nothing was changed. The note doesn't contain that text. Read it again and copy the words you want to replace."
        }
        "text_not_unique" => {
            "Nothing was changed. That text occurs more than once in the note. Include some words before or after it so it matches only once."
        }
        "text_has_marks" => {
            "Nothing was changed. Leave out the marks at the start of list items. Copy only the words in the note."
        }
        "mixed_formatting" => {
            "Nothing was changed. The text has more than one kind of formatting. Change the parts one by one."
        }
        "over_attachment" => {
            "Nothing was changed. The text to replace crosses a table or attachment. Change the words on either side separately."
        }
        "note_not_shown" => {
            "Nothing was changed. This computer couldn't verify which note was shown. Ask the person to open the note in Notes before trying again."
        }
        "notes_in_use" => {
            "Nothing was changed. Notes is in use, or Computer Use is busy. Wait until it is free before trying again."
        }
        "notes_unresponsive" => {
            "Nothing was changed. Notes didn't answer. Wait a few seconds, then read the note or list the folders before trying again."
        }
        "ticks_not_read" => {
            "Nothing was changed. You read this note without its lists and ticks, so it isn't sure what the change would touch. Read it again with `notes.get`. If `ticks` is `read` then, use that `revision`. If it isn't after two tries, ask the person to open this note in Notes: a window of Notes may be waiting there for an answer."
        }
        _ => return None,
    })
}

const SAVED: &str = "The change was saved on this computer. It isn't confirmed that it has reached the person's other devices.";
const SAVED_WITH_ALERT: &str = "The change was saved on this computer. It isn't confirmed that it has reached the person's other devices. The app added an alert by itself.";

const UNCERTAIN_CREATE: &str = "It isn't known whether the item was created, so there is no `id` for it. Look for it in the list before you try again.";
const UNCERTAIN_DELETE: &str = "It isn't known whether the item was deleted. Check whether it's still there before you try again.";
const UNCERTAIN_EDIT: &str =
    "It isn't known whether the change was saved. Read the item again before you try again.";

/// Added to the texts when the person's answer also gave a standing approval.
const APPROVAL_NOT_SAVED: &str =
    " The person also gave a standing approval for changes like this one. It wasn't saved.";
const APPROVAL_UNCONFIRMED: &str = " The person also gave a standing approval for changes like this one. It isn't confirmed that it was saved. Tell the person, who can check it under Permissions in Alfonso.";

/// A change that was saved and read back.
pub struct Done {
    id: String,
    /// Absent only for a deletion.
    revision: Option<String>,
    /// The app gave a new item an alert that the change didn't ask for.
    added_alerts: bool,
    #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
    added_as: Option<cerebellum_ability::helper_server::pim_changes::NoteListItem>,
    approval: StandingApproval,
}

impl Done {
    pub(crate) fn reply(self) -> Value {
        let mut result = json!({"status": "done", "id": self.id});
        if let Some(revision) = self.revision {
            result["revision"] = json!(revision);
        }
        #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
        if let Some(added_as) = self.added_as {
            result["added_as"] = json!(added_as);
        }
        let message = if self.added_alerts {
            SAVED_WITH_ALERT
        } else {
            SAVED
        };
        let approval = match self.approval {
            StandingApproval::AsAnswered => "",
            StandingApproval::NotSaved => APPROVAL_NOT_SAVED,
            StandingApproval::Unconfirmed => APPROVAL_UNCONFIRMED,
        };
        json!({"result": result, "message": format!("{message}{approval}")})
    }
}

/// A change that may have been saved.
pub struct Uncertain {
    operation: Operation,
    approval_lost: bool,
}

impl Uncertain {
    pub(crate) fn new(operation: Operation) -> Self {
        Self {
            operation,
            approval_lost: false,
        }
    }

    /// The same after an answer that included a standing approval, if
    /// `answered` says so.
    pub(super) fn with_lost_approval(self, answered: bool) -> Self {
        Self {
            approval_lost: answered,
            ..self
        }
    }

    pub(crate) fn reply(self) -> Value {
        use Operation::*;
        let message = match self.operation {
            RemindersCreate | EventsCreate | ContactsCreate | NotesCreate => UNCERTAIN_CREATE,
            RemindersDelete | EventsDelete | ContactsDelete | NotesDelete => UNCERTAIN_DELETE,
            RemindersComplete | RemindersReopen | RemindersEdit | EventsEdit | ContactsEdit
            | NotesAppend | NotesEdit => UNCERTAIN_EDIT,
        };
        let approval = if self.approval_lost {
            APPROVAL_NOT_SAVED
        } else {
            ""
        };
        json!({
            "result": {"status": "uncertain"},
            "effect_status": "effect_indeterminate",
            "message": format!("{message}{approval}"),
        })
    }
}

/// How the call ends once its `apply` was sent. A standing approval can only
/// have been saved after `Done`.
pub(crate) fn applied(
    operation: Operation,
    outcome: ApplyOutcome,
    approval: StandingApproval,
) -> Outcome {
    let approval_lost = approval != StandingApproval::AsAnswered;
    match outcome {
        ApplyOutcome::Done {
            id,
            revision,
            added_alerts,
        } => Outcome::ChangeDone(Done {
            id,
            revision,
            added_alerts,
            #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
            added_as: None,
            approval,
        }),
        #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
        ApplyOutcome::NotesAppended {
            id,
            revision,
            added_as,
        } => Outcome::ChangeDone(Done {
            id,
            revision: Some(revision),
            added_alerts: false,
            added_as: Some(added_as),
            approval,
        }),
        ApplyOutcome::Refused(code) => Outcome::ChangeRefused(Refusal {
            approval_lost,
            ..super::refused_by_helper(code)
        }),
        ApplyOutcome::Uncertain => Outcome::ChangeUncertain(Uncertain {
            operation,
            approval_lost,
        }),
    }
}

#[cfg(all(notes_reviewed, organizer_changes_reviewed, feature = "desk-probe"))]
pub(crate) fn reply_for_probe(operation: Operation, outcome: ApplyOutcome) -> Value {
    match applied(operation, outcome, StandingApproval::AsAnswered) {
        Outcome::ChangeDone(done) => done.reply(),
        Outcome::ChangeUncertain(uncertain) => uncertain.reply(),
        Outcome::ChangeRefused(refused) => refused.reply(),
        _ => unreachable!("organizer apply always answers as a change"),
    }
}

/// The text of `reply` if it is one from here. The model reads it in place of
/// words made from the reply's codes.
pub fn own_text(reply: &Map<String, Value>) -> Option<&str> {
    let text = reply.get("message")?.as_str()?;
    let own = match reply.get("outcome").and_then(Value::as_str) {
        Some(code) => [false, true]
            .into_iter()
            .any(|lost| refusal_text(code, lost).as_deref() == Some(text)),
        None => {
            let base = [APPROVAL_NOT_SAVED, APPROVAL_UNCONFIRMED]
                .into_iter()
                .find_map(|added| text.strip_suffix(added))
                .unwrap_or(text);
            [
                SAVED,
                SAVED_WITH_ALERT,
                UNCERTAIN_CREATE,
                UNCERTAIN_DELETE,
                UNCERTAIN_EDIT,
            ]
            .contains(&base)
        }
    };
    own.then_some(text)
}

/// How far a change had come when the approval policy refused it. The same
/// reason can mean different things to the Fonso.
pub(super) struct Moment {
    /// The change had been started under a live opt-in.
    pub(super) attempt_started: bool,
    /// The person was asked about it.
    pub(super) card_shown: bool,
    /// The recorded read of the item was cut.
    pub(super) read_cut: bool,
}

/// Every refusal by the approval policy goes through here. The match has no
/// catch-all, so a new reason can't get a code without somebody choosing it.
pub(super) fn refused_by_policy(reason: Refuse, moment: &Moment) -> Refusal {
    Refusal::new(match reason {
        Refuse::Grant if moment.attempt_started => "withdrawn",
        Refuse::Grant => "writes_not_allowed",
        Refuse::Place | Refuse::Projection => "place_unavailable",
        Refuse::StaleRead | Refuse::Diverged => "item_changed",
        Refuse::IncompleteTarget if moment.read_cut => "read_incomplete",
        Refuse::IncompleteTarget | Refuse::Sharing => "item_unverifiable",
        Refuse::Recurring => "item_recurring",
        Refuse::Role => "not_organizer",
        Refuse::SpanKind | Refuse::DueKind => "kind_mismatch",
        Refuse::Membership | Refuse::LinkedContact => "contact_out_of_scope",
        Refuse::Preservation | Refuse::PostalFacts => "content_would_be_lost",
        // The standing rules differ from those the decision was based on. If
        // the person was asked, the answer no longer counts. Otherwise the
        // rule that allowed the change is gone.
        Refuse::LookupChanged if moment.card_shown => "approval_changed",
        Refuse::LookupChanged => "withdrawn",
        Refuse::Ambiguous => "changes_unavailable",
        Refuse::Expired => "expired",
        Refuse::NotLive => "cancelled",
        Refuse::Declined => "declined",
        Refuse::AlwaysNotOfferable => "consent_unavailable",
        // Notes inspection refuses a locked note before passing any facts to policy.
        Refuse::ModeMismatch | Refuse::ContextMismatch | Refuse::Locked => "internal_error",
    })
}
