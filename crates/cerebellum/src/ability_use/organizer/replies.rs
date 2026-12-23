//! What a Fonso is told about a change to Calendar, Reminders or Contacts: that
//! it was saved, that nobody can tell, or why nothing was changed. All texts
//! are fixed, so nothing from the request, the item or the place is in them.
//! The owner still has to approve the wording before a release, so it can change.

use cerebellum_ability::changes::{Operation, Refuse};
use serde_json::{json, Map, Value};

use crate::{ability_helper::change_turn::ApplyOutcome, ability_use::host_command::Outcome};

#[cfg(test)]
mod tests;

/// A fixed code, and a fixed text for most codes. Nothing was changed.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Refusal(&'static str);

impl Refusal {
    pub(crate) const fn new(code: &'static str) -> Self {
        Self(code)
    }

    pub(crate) fn code(&self) -> &'static str {
        self.0
    }

    pub(crate) fn reply(&self) -> Value {
        let mut reply = json!({"outcome": self.0});
        if let Some(message) = message(self.0) {
            reply["message"] = json!(message);
        } else if self.0 == "consent_unavailable" {
            reply["retryable"] = json!(true);
        }
        reply
    }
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
        _ => return None,
    })
}

const SAVED: &str = "The change was saved on this computer. It isn't confirmed that it has reached the person's other devices.";
const SAVED_WITH_ALERT: &str = "The change was saved on this computer. It isn't confirmed that it has reached the person's other devices. The app added an alert by itself.";

const UNCERTAIN_CREATE: &str = "It isn't known whether the item was created, so there is no `id` for it. Look for it in the list before you try again.";
const UNCERTAIN_DELETE: &str = "It isn't known whether the item was deleted. Check whether it's still there before you try again.";
const UNCERTAIN_EDIT: &str =
    "It isn't known whether the change was saved. Read the item again before you try again.";

/// A change that was saved and read back.
pub(crate) struct Done {
    id: String,
    /// Absent only for a deletion.
    revision: Option<String>,
    /// The app gave a new item an alert that the change didn't ask for.
    added_alerts: bool,
}

impl Done {
    pub(crate) fn reply(self) -> Value {
        let mut result = json!({"status": "done", "id": self.id});
        if let Some(revision) = self.revision {
            result["revision"] = json!(revision);
        }
        let message = if self.added_alerts {
            SAVED_WITH_ALERT
        } else {
            SAVED
        };
        json!({"result": result, "message": message})
    }
}

/// The reply when the change may have been saved.
pub(crate) fn uncertain(operation: Operation) -> Value {
    use Operation::*;
    let message = match operation {
        RemindersCreate | EventsCreate | ContactsCreate | NotesCreate => UNCERTAIN_CREATE,
        RemindersDelete | EventsDelete | ContactsDelete | NotesDelete => UNCERTAIN_DELETE,
        RemindersComplete | RemindersReopen | RemindersEdit | EventsEdit | ContactsEdit
        | NotesAppend | NotesEdit => UNCERTAIN_EDIT,
    };
    json!({
        "result": {"status": "uncertain"},
        "effect_status": "effect_indeterminate",
        "message": message,
    })
}

/// How the call ends once its `apply` was sent.
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "The step that sends the `apply` will call it")
)]
pub(crate) fn applied(operation: Operation, outcome: ApplyOutcome) -> Outcome {
    match outcome {
        ApplyOutcome::Done {
            id,
            revision,
            added_alerts,
        } => Outcome::ChangeDone(Done {
            id,
            revision,
            added_alerts,
        }),
        ApplyOutcome::Refused(code) => Outcome::ChangeRefused(super::refused_by_helper(code)),
        ApplyOutcome::Uncertain => Outcome::ChangeUncertain(operation),
    }
}

/// The text of `reply` if it is one from here. The model reads it in place of
/// words made from the reply's codes.
pub(crate) fn own_text(reply: &Map<String, Value>) -> Option<&str> {
    let text = reply.get("message")?.as_str()?;
    let own = match reply.get("outcome").and_then(Value::as_str) {
        Some(code) => message(code) == Some(text),
        None => [
            SAVED,
            SAVED_WITH_ALERT,
            UNCERTAIN_CREATE,
            UNCERTAIN_DELETE,
            UNCERTAIN_EDIT,
        ]
        .contains(&text),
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
        // The first two are mistakes of the host. The third is only about
        // Notes, which this path doesn't serve.
        Refuse::ModeMismatch | Refuse::ContextMismatch | Refuse::Locked => "internal_error",
    })
}
