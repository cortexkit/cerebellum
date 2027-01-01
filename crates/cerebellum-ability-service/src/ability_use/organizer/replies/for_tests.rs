use super::*;
use cerebellum_ability::helper_server::pim_changes::ChangeRefusal;

/// A refusal's code, what its text must say, and what it must not.
pub const TEXTS: [(&str, &[&str], &[&str]); 18] = [
    (
        "writes_not_allowed",
        &["Don't try again", "your settings in Alfonso"],
        &[],
    ),
    (
        "changes_unavailable",
        &["Don't try again", "your settings in Alfonso"],
        &[],
    ),
    (
        "call_key_required",
        &["aren't possible this way", "don't try again"],
        &[],
    ),
    ("read_required", &["Read it first"], &[]),
    ("read_incomplete", &["`get`", "in the app"], &[]),
    ("item_changed", &["Read the item again", "try again"], &[]),
    ("item_not_found", &["List the items again"], &[]),
    ("item_unverifiable", &["invited", "in the app"], &["again"]),
    ("place_unavailable", &["Don't try again"], &[]),
    ("item_recurring", &["repeats", "in the app"], &["again"]),
    ("not_organizer", &["organizes", "in the app"], &["again"]),
    (
        "kind_mismatch",
        &["birthday", "subscribed", "in the app"],
        &["again"],
    ),
    (
        "contact_out_of_scope",
        &["group", "linked", "in the app"],
        &["again"],
    ),
    (
        "content_would_be_lost",
        &["address", "name", "in the app"],
        &["again"],
    ),
    ("preview_too_large", &["Make a smaller change"], &[]),
    ("approval_changed", &["Call again"], &[]),
    ("helper_unavailable", &["You can try again"], &["Don't"]),
    ("not_saved", &["refused to save", "Don't try"], &[]),
];

pub const OPERATIONS: [Operation; 11] = [
    Operation::RemindersComplete,
    Operation::RemindersReopen,
    Operation::RemindersCreate,
    Operation::RemindersEdit,
    Operation::RemindersDelete,
    Operation::EventsCreate,
    Operation::EventsEdit,
    Operation::EventsDelete,
    Operation::ContactsCreate,
    Operation::ContactsEdit,
    Operation::ContactsDelete,
];

pub fn deletes(operation: Operation) -> bool {
    use Operation::*;
    matches!(operation, RemindersDelete | EventsDelete | ContactsDelete)
}

pub(super) fn done(operation: Operation, added_alerts: bool) -> ApplyOutcome {
    ApplyOutcome::Done {
        id: "opaque".into(),
        revision: (!deletes(operation)).then(|| "next".into()),
        added_alerts,
    }
}

pub(super) fn reply(operation: Operation, outcome: ApplyOutcome) -> Value {
    reply_with(operation, outcome, StandingApproval::AsAnswered)
}

fn reply_with(operation: Operation, outcome: ApplyOutcome, approval: StandingApproval) -> Value {
    match applied(operation, outcome, approval) {
        Outcome::ChangeDone(done) => done.reply(),
        Outcome::ChangeUncertain(uncertain) => uncertain.reply(),
        Outcome::ChangeRefused(refusal) => refusal.reply(),
        _ => panic!("not the result of a change"),
    }
}

pub fn refusal(code: &'static str) -> Value {
    Refusal::new(code).reply()
}

pub fn refusal_after_unsaved_approval(code: &'static str) -> Value {
    Refusal::new(code).with_lost_approval().reply()
}

pub fn saved(operation: Operation, added_alerts: bool) -> Value {
    reply(operation, done(operation, added_alerts))
}

pub fn uncertain(operation: Operation) -> Value {
    reply(operation, ApplyOutcome::Uncertain)
}

pub fn standing_approval_replies() -> Vec<(Value, Value, &'static str)> {
    use StandingApproval::{NotSaved, Unconfirmed};
    let operation = Operation::EventsCreate;
    let of = |outcome: ApplyOutcome, approval| reply_with(operation, outcome, approval);
    let plain = |outcome: ApplyOutcome| reply(operation, outcome);
    let mut replies = Vec::new();
    for outcome in [
        done(operation, false),
        done(operation, true),
        ApplyOutcome::Uncertain,
        ApplyOutcome::Refused(ChangeRefusal::NotSaved),
    ] {
        replies.push((
            plain(outcome.clone()),
            of(outcome, NotSaved),
            "It wasn't saved.",
        ));
    }
    let made = done(operation, false);
    replies.push((
        plain(made.clone()),
        of(made, Unconfirmed),
        "It isn't confirmed that it was saved.",
    ));
    replies
}
