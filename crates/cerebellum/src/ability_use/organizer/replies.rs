//! Refusals of a change to Calendar, Reminders or Contacts. Each means that
//! nothing was changed. The texts are provisional.

use cerebellum_ability::changes::Refuse;
use serde_json::{json, Value};

/// A fixed code and text. Nothing in it comes from the request, the item or
/// the place.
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
        }
        reply
    }
}

fn message(code: &str) -> Option<&'static str> {
    Some(match code {
        "read_required" => {
            "Nothing was changed. You haven't read this item in this place with this `revision` since changes were turned on. Read it first, then pass the `id` and `revision` from that reply. An item that comes back without a `revision` can't be changed here."
        }
        "read_incomplete" => {
            "Nothing was changed. Part of this item was cut when you read it. Read this one item with the ability's `get` operation, then try again with the `revision` from that reply. If its `truncated` list isn't empty there either, the item can't be changed here: the person has to change it in the app."
        }
        _ => return None,
    })
}

/// How far a change had come when the approval policy refused it. The same
/// reason can mean different things to the Fonso.
#[allow(
    dead_code,
    reason = "Read once every policy reason has its own refusal code"
)]
pub(super) struct Moment {
    /// The change had been started under a live opt-in.
    pub(super) attempt_started: bool,
    /// The person was asked about it.
    pub(super) card_shown: bool,
    /// The recorded read of the item was cut.
    pub(super) read_cut: bool,
}

/// Every refusal by the approval policy goes through here. The reasons don't
/// have their own codes yet, so all of them get the one code that asks for
/// nothing and says not to retry.
pub(super) fn refused_by_policy(_reason: Refuse, _moment: &Moment) -> Refusal {
    Refusal::new("changes_unavailable")
}
