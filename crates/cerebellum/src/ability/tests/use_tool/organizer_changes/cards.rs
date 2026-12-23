//! The card for one change, its answers and the standing approval that an
//! answer can add. Approvals and the steps after the answer are scripted. The
//! tests in the modules below use the real steps.

use std::future::Future;

use cerebellum_ability::helper_server::pim_changes::{ChangeRefusal, InspectReply};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

use super::*;
use crate::{
    ability_changes::{Phase, Step},
    ability_use::organizer::replies::Refusal,
};

mod privacy;
#[cfg(organizer_changes_reviewed)]
mod real_helper;
mod samples;
mod sent;
mod whole;

const REQUEST: &str = wire::CONSENT_REQUEST;
const AWAIT: &str = wire::CONSENT_AWAIT;
const WITHDRAW: &str = wire::CONSENT_WITHDRAW;
const NOT_SAVED: &str = "standing approval for changes like this one. It wasn't saved.";
const UNCONFIRMED: &str = "It isn't confirmed that it was saved.";

/// What happens to a change after its answer.
struct Final {
    /// The second `inspect`. `None` finds what the first one found.
    fresh: Mutex<Option<Value>>,
    during_apply: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    outcome: Mutex<ApplyOutcome>,
    applies: AtomicUsize,
    /// Ends the change without an `apply`, before or after the final check.
    stops: Mutex<Option<Stops>>,
    /// Whether a standing rule allowed each `apply`.
    by_rule: Mutex<Vec<bool>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Stops {
    BeforeCheck,
    AfterCheck,
}

impl Final {
    fn applies(&self) -> usize {
        self.applies.load(Ordering::SeqCst)
    }

    fn finds(&self, inspected: Value) {
        *self.fresh.lock().unwrap() = Some(inspected);
    }

    fn ends_as(&self, outcome: ApplyOutcome) {
        *self.outcome.lock().unwrap() = outcome;
    }

    fn while_applying(&self, run: impl FnOnce() + Send + 'static) {
        *self.during_apply.lock().unwrap() = Some(Box::new(run));
    }
}

fn done(revision: &str) -> ApplyOutcome {
    ApplyOutcome::Done {
        id: "task".into(),
        revision: Some(revision.into()),
        added_alerts: false,
    }
}

async fn finish(admitted: Admitted, last: Arc<Final>, helper: Arc<Helper>) -> Outcome {
    let approved = match admitted.ask().await {
        Ok(approved) => approved,
        Err(refusal) => return Outcome::ChangeRefused(refusal),
    };
    assert!(!approved.admission().terminal.witness.committed());
    let stops = *last.stops.lock().unwrap();
    if stops == Some(Stops::BeforeCheck) {
        return approved.refused(Refusal::new("expired"));
    }
    let fresh = last.fresh.lock().unwrap().take();
    let fresh = fresh.unwrap_or_else(|| helper.inspect.lock().unwrap().clone());
    let Ok(InspectReply::Inspected { inspection }) = serde_json::from_value(fresh) else {
        panic!("an inspection");
    };
    let fresh = Clone::clone(&*inspection);
    let finalized = match approved.finalize(inspection) {
        Ok(finalized) => finalized,
        Err(refusal) => return Outcome::ChangeRefused(refusal),
    };
    if stops == Some(Stops::AfterCheck) {
        return finalized.completion.refused(Refusal::new("withdrawn"));
    }
    // What an `apply` is made from.
    assert!(fresh == *finalized.inspection);
    assert!(matches!(finalized.expected, ExpectedResult::Present { .. }));
    assert!(!finalized.admission.terminal.witness.committed());
    last.by_rule.lock().unwrap().push(finalized.by_rule);
    last.applies.fetch_add(1, Ordering::SeqCst);
    if let Some(run) = last.during_apply.lock().unwrap().take() {
        run();
    }
    let outcome = last.outcome.lock().unwrap().clone();
    finalized.completion.applied(outcome)
}

/// The Mac of [`super::rig`] with an Approvals service that shows complete
/// texts. The one reminder has been read.
async fn asking() -> (Rig, Arc<Final>) {
    let mut rig = rig();
    let last = Arc::new(Final {
        fresh: Mutex::default(),
        during_apply: Mutex::default(),
        outcome: Mutex::new(done("2")),
        applies: AtomicUsize::new(0),
        stops: Mutex::default(),
        by_rule: Mutex::default(),
    });
    let (state, helper) = (last.clone(), rig.helper.clone());
    rig.management().ability_access_fixture.finish_change = Some(Arc::new(move |admitted| {
        Box::pin(finish(admitted, state.clone(), helper.clone()))
    }));
    rig.approval_features(true, true);
    rig.list(&[reminder("1", &[])]).await;
    rig.inspect_replies(inspected_task("1"));
    (rig, last)
}

impl Rig {
    fn approval_features(&self, complete_texts: bool, option_presence: bool) {
        self.service.report_features(Some(CingulateFeatures {
            transient_preview_once: complete_texts,
            option_presence,
            ..Default::default()
        }));
    }

    fn cards(&self) -> Vec<Value> {
        let calls = self.service.calls().into_iter();
        calls
            .filter(|(method, _)| method == REQUEST)
            .map(|(_, params)| params)
            .collect()
    }

    /// Run `change` and answer its card with the record `answer` makes for it.
    async fn answered(
        &self,
        change: impl Future<Output = Value>,
        answer: impl FnOnce(&Value) -> Value,
    ) -> (Value, Value) {
        let (called, waiting) = oneshot::channel();
        let (send, reply) = oneshot::channel();
        self.service
            .then(REQUEST, Reply::Result(json!({"elicitation_id": "el_1"})))
            .then(AWAIT, Reply::Controlled { called, reply });
        tokio::pin!(change);
        tokio::select! {
            biased;
            reply = &mut change => panic!("it ended without a card: {reply}"),
            called = waiting => called.unwrap(),
        }
        let card = self.cards().pop().unwrap();
        send.send(answer(&card)).unwrap();
        (card, change.await)
    }

    async fn complete_answered(&self, revision: &str, choice: &str) -> (Value, Value) {
        self.answered(self.complete(revision), |card| chosen(card, choice))
            .await
    }

    fn rules(&self) -> Vec<Rule> {
        let changes = self.changes().load(|| true).unwrap();
        changes
            .image()
            .map_or_else(Vec::new, |image| image.rules.clone())
    }

    /// Approvals is told that the card no longer counts.
    async fn card_is_withdrawn(&self) {
        let sent = async {
            while !self.service.methods().contains(&WITHDRAW.to_owned()) {
                tokio::task::yield_now().await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), sent)
            .await
            .unwrap();
    }

    fn expect_withdrawal(&self) {
        self.service.then(WITHDRAW, Reply::Result(json!({})));
    }
}

/// The record of the card as Approvals serves it to the requester.
fn record(card: &Value, state: &str, choice: Option<&str>) -> Value {
    let preview = &card["transient_preview"];
    let shown = json!({"label": preview["label"], "text": preview["text"]});
    let mut record = json!({
        "elicitation_id": "el_1", "state": state,
        "requester_ref": card["requester_ref"],
        "preview_digest": format!("{:x}", Sha256::digest(shown.to_string())),
    });
    if let Some(choice) = choice {
        record["answered_choice_id"] = json!(choice);
    }
    record
}

fn chosen(card: &Value, choice: &str) -> Value {
    let mut answer = record(card, "answered", Some(choice));
    if choice == "always" {
        answer["presence"] = json!("verified");
    }
    answer
}

fn choices(card: &Value) -> Vec<&str> {
    let options = card["options"].as_array().unwrap().iter();
    options
        .map(|option| option["id"].as_str().unwrap())
        .collect()
}

fn said(reply: &Value) -> &str {
    reply["message"].as_str().unwrap()
}

#[tokio::test]
async fn one_card_shows_the_whole_change_and_nothing_personal_is_stored() {
    let (rig, last) = asking().await;
    let (card, reply) = rig.complete_answered("1", "once").await;
    assert_eq!(reply["result"]["status"], "done", "{reply}");
    assert!(!said(&reply).contains("standing approval"), "{reply}");
    assert_eq!(last.applies(), 1);
    assert!(rig.rules().is_empty());
    assert_eq!(rig.service.methods(), [REQUEST, AWAIT]);

    let preview = &card["transient_preview"];
    assert_eq!(preview["complete"], true);
    let text = preview["text"].as_str().unwrap();
    assert!(text.starts_with("Computer: "), "{text}");
    assert!(text.contains("Reminder: “private-title”"), "{text}");
    assert!(text.contains("List: “private-list” (“private-account”)"));
    assert!(text.ends_with("\n\n“Always allow” also approves this change. This Fonso can then go on marking reminders as done in this list without asking, until you remove that in Permissions."), "{text}");
    assert_eq!(card["title"], "Mark a reminder as done");
    assert_eq!(card["prompt"], "Mark this reminder as done?");
    assert!(card.get("require_presence").is_none());
    assert_eq!(
        card["options"],
        json!([
            {"id": "once", "label": "Allow once", "effect": "grant", "once": true},
            {"id": "always", "effect": "grant", "require_presence": true,
                "label": "Always allow marking reminders as done in this list"},
            {"id": "deny", "label": "Don't allow", "effect": "decline"},
        ])
    );
    for (member, value) in [
        ("kind", json!("consent")),
        ("default", json!("deny")),
        ("on_expiry", json!("deny")),
        ("scope", json!({"operation": COMPLETE})),
    ] {
        assert_eq!(card[member], value);
    }
    let mut stored = card.clone();
    stored.as_object_mut().unwrap().remove("transient_preview");
    let export = rig.planes.browser.journal_export_for_test().await;
    let id = card["requester_ref"].as_str().unwrap();
    assert!(export.contains(id), "the audit row names the card");
    for kept in [stored.to_string(), export, reply.to_string()] {
        assert!(!kept.contains("private-"), "{kept}");
    }
}

#[tokio::test]
async fn always_needs_verified_presence_but_once_ignores_presence() {
    for presence in [None, Some("unverified"), Some("Verified"), Some("")] {
        let (rig, last) = asking().await;
        let (card, reply) = rig
            .answered(rig.complete("1"), |card| {
                rig.expect_withdrawal();
                let mut answer = record(card, "answered", Some("always"));
                if let Some(presence) = presence {
                    answer["presence"] = json!(presence);
                }
                answer
            })
            .await;
        assert_eq!(choices(&card), ["once", "always", "deny"]);
        assert_eq!(
            reply["outcome"], "consent_unavailable",
            "{presence:?}: {reply}"
        );
        rig.card_is_withdrawn().await;
        assert_eq!(last.applies(), 0);
        assert!(rig.rules().is_empty());
    }

    let (rig, last) = asking().await;
    let (_, reply) = rig
        .answered(rig.complete("1"), |card| {
            let mut answer = chosen(card, "once");
            answer["presence"] = json!("unverified");
            answer
        })
        .await;
    assert_eq!(reply["result"]["status"], "done", "{reply}");
    assert_eq!(last.applies(), 1);
    assert!(rig.rules().is_empty());
}

#[tokio::test]
async fn a_service_without_option_presence_only_offers_once_and_deny() {
    let (rig, last) = asking().await;
    rig.service.report_features(Some(CingulateFeatures {
        transient_preview_once: true,
        card_presence: true,
        ..Default::default()
    }));
    let (card, reply) = rig
        .answered(rig.complete("1"), |card| {
            rig.expect_withdrawal();
            chosen(card, "always")
        })
        .await;
    assert_eq!(choices(&card), ["once", "deny"]);
    assert_eq!(card["prompt"], "Mark this reminder as done?");
    assert!(!card["transient_preview"]["text"]
        .as_str()
        .unwrap()
        .contains("Always allow"));
    assert_eq!(reply["outcome"], "consent_unavailable", "{reply}");
    rig.card_is_withdrawn().await;
    assert_eq!(last.applies(), 0);
    assert!(rig.rules().is_empty());

    let (_, reply) = rig.complete_answered("1", "once").await;
    assert_eq!(reply["result"]["status"], "done", "{reply}");
    assert_eq!(last.applies(), 1);
    assert!(rig.rules().is_empty());
}

#[tokio::test]
async fn an_always_answer_saves_the_rule_for_this_kind_of_change_in_this_place() {
    let (rig, last) = asking().await;
    let changes = rig.changes().clone();
    last.while_applying(move || {
        let changes = changes.load(|| true).unwrap();
        assert!(changes.image().unwrap().rules.is_empty());
    });
    let (_, reply) = rig.complete_answered("1", "always").await;
    assert_eq!(reply["result"]["revision"], "2", "{reply}");
    assert!(!said(&reply).contains("standing approval"), "{reply}");
    let rules = rig.rules();
    let [rule] = rules.as_slice() else {
        panic!("one rule");
    };
    assert_eq!(rule.labels.place, "private-list");
    assert_eq!(rule.labels.account, "private-account");
    assert_eq!(rule.key.place, "home");

    // The next one runs without a card, and any other change still asks.
    rig.inspect_replies(inspected_task("2"));
    last.ends_as(done("3"));
    let reply = rig.complete("2").await;
    assert_eq!(reply["result"]["revision"], "3", "{reply}");
    assert_eq!(rig.cards().len(), 1);
    assert_eq!(*last.by_rule.lock().unwrap(), [false, true]);
    rig.inspect_replies(inspected_task("3"));
    let reopen = rig.change(REMINDERS, REOPEN, task("home", "3"));
    let (_, reply) = rig.answered(reopen, |card| chosen(card, "deny")).await;
    assert_eq!(reply["outcome"], "declined", "{reply}");
    assert_eq!(last.applies(), 2);
}

/// The place has the same name and account as another, or that isn't known.
fn with_name(mut inspected: Value, unique: &str) -> Value {
    inspected["inspection"]["place"]["name_unique"] = json!(unique);
    inspected
}

#[tokio::test]
async fn always_is_not_offered_and_not_accepted_where_it_would_be_unclear() {
    for case in ["same name", "unknown name", "two groups", "deletion"] {
        let (rig, last) = asking().await;
        let mut change = (REMINDERS, COMPLETE, task("home", "1"));
        match case {
            "same name" => rig.inspect_replies(with_name(inspected_task("1"), "no")),
            "unknown name" => rig.inspect_replies(with_name(inspected_task("1"), "unknown")),
            "deletion" => change.1 = "reminders.delete",
            _ => {
                let person = json!({"items": [{"id": "person", "groups": ["family", "team"],
                    "revision": "1", "truncated": []}]});
                rig.begin_read(CONTACTS).unwrap().record_reply(&person);
                rig.inspect_replies(inspected_person(
                    json!([{"id": "team", "name": "private-team"}]),
                ));
                let input = json!({"group": "family", "id": "person", "revision": "1",
                    "fields": {"given_name": "Eve"}});
                change = (CONTACTS, "contacts.edit", input);
            }
        }
        let (ability, action, input) = change;
        let run = rig.change(ability, action, input);
        let (card, reply) = rig
            .answered(run, |card| {
                rig.expect_withdrawal();
                chosen(card, "always")
            })
            .await;
        assert_eq!(choices(&card), ["once", "deny"], "{case}");
        let text = card["transient_preview"]["text"].as_str().unwrap();
        assert!(!text.contains("Always allow"), "{case}: {text}");
        if case == "two groups" {
            assert!(text.contains("- The group “private-family”"), "{text}");
            assert!(text.contains("- The group “private-team”"), "{text}");
        }
        assert_eq!(reply["outcome"], "consent_unavailable", "{case}: {reply}");
        rig.card_is_withdrawn().await;
        assert_eq!(last.applies(), 0);
        assert!(rig.rules().is_empty());
    }
}

#[tokio::test]
async fn an_always_answer_is_refused_when_the_name_is_no_longer_unique() {
    let (rig, last) = asking().await;
    last.finds(with_name(inspected_task("1"), "no"));
    let (_, reply) = rig.complete_answered("1", "always").await;
    assert_eq!(reply["outcome"], "item_changed", "{reply}");
    assert!(said(&reply).ends_with(NOT_SAVED), "{reply}");
    assert_eq!(last.applies(), 0);
    assert!(rig.rules().is_empty());

    // For this one change it doesn't matter.
    last.finds(with_name(inspected_task("1"), "no"));
    let (_, reply) = rig.complete_answered("1", "once").await;
    assert_eq!(reply["result"]["status"], "done", "{reply}");
}

#[tokio::test]
async fn a_change_whose_shown_names_or_facts_differ_at_the_end_is_refused() {
    let mut renamed = inspected_task("1");
    renamed["inspection"]["place"]["name"] = json!("private-other");
    let mut read_only = inspected_task("1");
    read_only["inspection"]["store"]["readable"][0]["resolution"]["unique"]["access"] =
        json!("read_only");
    for (fresh, outcome) in [
        (renamed, "item_changed"),
        (inspected_task("2"), "item_changed"),
        (read_only, "place_unavailable"),
    ] {
        let (rig, last) = asking().await;
        last.finds(fresh);
        let (_, reply) = rig.complete_answered("1", "once").await;
        assert_eq!(reply["outcome"], outcome, "{reply}");
        assert!(!said(&reply).contains("standing approval"), "{reply}");
        assert_eq!(last.applies(), 0);
    }
}

#[tokio::test]
async fn only_an_answer_to_exactly_this_card_and_text_counts() {
    for (member, value) in [
        ("preview_digest", Value::Null),
        ("preview_digest", json!("0".repeat(64))),
        ("requester_ref", json!("another-card")),
        ("elicitation_id", json!("el_2")),
        ("answered_choice_id", json!("approve")),
    ] {
        for choice in ["once", "always"] {
            let (rig, last) = asking().await;
            let answer = |card: &Value| {
                rig.expect_withdrawal();
                let mut record = chosen(card, choice);
                record[member] = value.clone();
                record
            };
            let (_, reply) = rig.answered(rig.complete("1"), answer).await;
            assert_eq!(reply["outcome"], "consent_unavailable", "{member}: {reply}");
            rig.card_is_withdrawn().await;
            assert_eq!(last.applies(), 0, "{member}");
        }
    }
}

/// Approvals refuses an answer without the challenge that this device got for
/// this card. The card then stays open, so the requester sees no answer.
#[tokio::test]
async fn a_stale_challenge_or_a_service_without_complete_texts_allows_nothing() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/vectors/transient-preview-v1/approve-refusals.json");
    let sample: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    for refused in [
        "without_challenge",
        "another_cards_challenge",
        "another_devices_challenge",
    ] {
        let state = &sample[refused]["reply"]["result"]["elicitation"]["state"];
        assert_eq!(state, "pending", "{refused}");
    }
    let (rig, last) = asking().await;
    let (_, reply) = rig
        .answered(rig.complete("1"), |card| {
            let expired = record(card, "expired", None);
            rig.service.then(AWAIT, Reply::Result(expired));
            record(card, "pending", None)
        })
        .await;
    assert_eq!(reply["outcome"], "expired", "{reply}");
    assert_eq!(last.applies(), 0);

    rig.approval_features(false, true);
    let reply = rig.complete("1").await;
    assert_eq!(reply["outcome"], "consent_unavailable", "{reply}");
    assert_eq!(rig.cards().len(), 1, "no second card was filed");
    assert_eq!(last.applies(), 0);
}

fn inspected_event(revision: &str, invited: bool) -> Value {
    let invitees = if invited {
        json!([{"name": "private-guest", "address": "mailto:guest@example.com"}])
    } else {
        json!([])
    };
    json!({"status": "inspected", "inspection": {
        "store": {"readable": [{"id": "first", "resolution": {"unique": {
            "source": "account", "kind": "calendar", "access": "write", "sharing": "unknown"
        }}}]},
        "place": {"name": "private-calendar", "account": "private-account", "name_unique": "yes"},
        "subject": {"kind": "existing", "fresh": {
            "place": "first", "item": "event", "revision": revision, "complete": "yes",
            "details": {"events": {"recurring": "no", "role": "organizer",
                "invitees": if invited { "yes" } else { "no" }, "span_kind": "timed"}}
        }, "before": {"store": "event", "values": {
            "title": "private-event", "notes": "", "location": "",
            "span": {"kind": "timed", "start_ms": 0, "end_ms": 60_000},
            "original_start_ms": null, "invitees": invitees, "alerts": [], "map_place": false
        }}},
    }})
}

#[tokio::test]
async fn an_event_that_gains_an_invitee_always_asks_and_names_the_invitee() {
    let (rig, last) = asking().await;
    let read = |revision: &str| {
        let event = json!({"item": {"id": "event", "calendar": "first",
            "revision": revision, "truncated": []}});
        rig.begin_read(CALENDAR).unwrap().record_reply(&event);
    };
    let edit = |revision: &str| {
        let input = json!({"calendar": "first", "id": "event", "revision": revision,
            "fields": {"title": "private-new"}});
        rig.change(CALENDAR, "events.edit", input)
    };
    // Someone is invited while the card is open.
    read("1");
    rig.inspect_replies(inspected_event("1", false));
    last.finds(inspected_event("2", true));
    let (card, reply) = rig.answered(edit("1"), |card| chosen(card, "always")).await;
    assert_eq!(choices(&card), ["once", "always", "deny"]);
    assert_eq!(reply["outcome"], "item_changed", "{reply}");
    assert!(rig.rules().is_empty());

    // Later there is a rule, which covers the event only without invitees.
    rig.save_rule(CALENDAR, Operation::EventsEdit, "first");
    let covered = edit("1").await;
    assert_eq!(covered["result"]["status"], "done", "{covered}");
    assert_eq!(rig.cards().len(), 1);
    // They are invited between the first look and the last one.
    last.finds(inspected_event("2", true));
    let reply = edit("1").await;
    assert_eq!(reply["outcome"], "item_changed", "{reply}");
    read("2");
    rig.inspect_replies(inspected_event("2", true));
    let (card, reply) = rig.answered(edit("2"), |card| chosen(card, "once")).await;
    assert_eq!(choices(&card), ["once", "deny"]);
    let text = card["transient_preview"]["text"].as_str().unwrap();
    assert!(text.contains("private-guest"), "{text}");
    assert!(text.contains("may be notified"), "{text}");
    assert_eq!(reply["result"]["status"], "done", "{reply}");
    assert_eq!(last.applies(), 2);
}

#[tokio::test]
async fn a_list_that_is_now_known_as_shared_asks_again_despite_a_rule() {
    let (rig, last) = asking().await;
    rig.save_complete_rule();
    let mut shared = inspected_task("1");
    shared["inspection"]["store"]["readable"][0]["resolution"]["unique"]["sharing"] =
        json!({"verified_shared": {"identity": "shared", "revision": "1"}});
    // It becomes known only at the last look.
    last.finds(shared.clone());
    rig.assert_refused("1", "item_changed").await;
    assert!(rig.cards().is_empty());

    rig.inspect_replies(shared);
    let (card, reply) = rig.complete_answered("1", "deny").await;
    let text = card["transient_preview"]["text"].as_str().unwrap();
    assert!(
        text.contains("(“private-account”), shared with others\n"),
        "{text}"
    );
    assert_eq!(reply["outcome"], "declined", "{reply}");
    assert_eq!(last.applies(), 0);
}

#[tokio::test]
async fn a_withdrawal_while_the_card_is_open_ends_it_even_after_a_re_enable() {
    let (rig, last) = asking().await;
    let (called, waiting) = oneshot::channel();
    let (send, reply) = oneshot::channel();
    rig.service
        .then(REQUEST, Reply::Result(json!({"elicitation_id": "el_1"})))
        .then(AWAIT, Reply::Controlled { called, reply });
    rig.expect_withdrawal();
    let withdraw = async {
        waiting.await.unwrap();
        rig.turn_off();
        rig.turn_on();
    };
    let (reply, ()) = tokio::join!(rig.complete("1"), withdraw);
    assert_eq!(reply["outcome"], "withdrawn", "{reply}");
    // An answer that arrives after that is not used.
    let card = rig.cards().pop().unwrap();
    send.send(chosen(&card, "always")).unwrap();
    rig.card_is_withdrawn().await;
    assert_eq!(last.applies(), 0);
    assert!(rig.rules().is_empty());
}

#[tokio::test]
async fn a_rule_that_appears_while_the_card_is_open_makes_the_answer_void() {
    let (rig, last) = asking().await;
    let (_, reply) = rig
        .answered(rig.complete("1"), |card| {
            rig.save_complete_rule();
            chosen(card, "always")
        })
        .await;
    assert_eq!(reply["outcome"], "approval_changed", "{reply}");
    assert_eq!(last.applies(), 0);
    assert_eq!(rig.rules().len(), 1);
}

#[tokio::test]
async fn no_rule_is_saved_under_a_later_opt_in_or_beside_the_same_one() {
    for case in ["off and on", "off", "grant removed", "same rule"] {
        let (rig, last) = asking().await;
        let changes = rig.changes().clone();
        let grants = rig.planes.management.ability_grants.clone().unwrap();
        let all = [REMINDERS, CONTACTS, CALENDAR].map(|ability| rig.grant(ability));
        let key = (case == "same rule").then(|| {
            let rule = rig.save_complete_rule();
            let mut changes = rig.changes().load(|| true).unwrap();
            assert!(changes.remove_rule(&rule.id, |_| {}).unwrap());
            rule
        });
        last.while_applying(move || match key {
            Some(rule) => {
                let mut changes = changes.load(|| true).unwrap();
                let key = rule.key.to_rule_key();
                let absent = SaveExpectation::Absent;
                let saved =
                    changes.save_rule(&all[0], COMPUTER, &key, absent, rule.labels.clone(), 10);
                assert!(saved.is_ok());
            }
            None if case == "grant removed" => {
                grants.revoke(AGENT, REMINDERS).unwrap().unwrap();
            }
            None => {
                turn_off(&changes);
                if case == "off and on" {
                    turn_on(&changes, &all);
                }
            }
        });
        let (_, reply) = rig.complete_answered("1", "always").await;
        assert_eq!(reply["result"]["status"], "done", "{case}: {reply}");
        assert!(said(&reply).starts_with("The change was saved"), "{reply}");
        assert!(said(&reply).ends_with(NOT_SAVED), "{case}: {reply}");
        assert_eq!(rig.rules().len(), usize::from(case == "same rule"));
    }
}

#[tokio::test]
async fn a_rule_that_could_not_be_saved_is_reported_and_an_unconfirmed_one_blocks_changes() {
    let final_sync = (Step::Final, Phase::Sync);
    for (faults, says) in [
        // Nothing was written.
        (vec![(Step::Pending, Phase::Before)], NOT_SAVED),
        // It was written, and then taken back for certain.
        (vec![final_sync], NOT_SAVED),
        (vec![final_sync, (Step::Recheck, Phase::Sync)], UNCONFIRMED),
    ] {
        let (rig, last) = asking().await;
        rig.changes().fail_at(&faults);
        let (_, reply) = rig.complete_answered("1", "always").await;
        assert_eq!(reply["result"]["status"], "done", "{reply}");
        assert!(said(&reply).starts_with("The change was saved"), "{reply}");
        assert!(said(&reply).contains(says), "{faults:?}: {reply}");
        if says == UNCONFIRMED {
            rig.assert_refused("1", "changes_unavailable").await;
            assert_eq!(last.applies(), 1);
        }
        // Once the interrupted write is settled there is no rule, and changes
        // are possible again.
        rig.changes().fail_at(&[]);
        assert!(rig.rules().is_empty());
        rig.list(&[reminder("1", &[])]).await;
        let (_, reply) = rig.complete_answered("1", "deny").await;
        assert_eq!(reply["outcome"], "declined", "{reply}");
    }
}

#[tokio::test]
async fn a_change_that_was_refused_or_is_uncertain_saves_no_rule() {
    for (outcome, code) in [
        (
            ApplyOutcome::Refused(ChangeRefusal::NotSaved),
            json!({"outcome": "not_saved"}),
        ),
        (
            ApplyOutcome::Uncertain,
            json!({"result": {"status": "uncertain"}}),
        ),
    ] {
        let (rig, last) = asking().await;
        last.ends_as(outcome);
        let (_, reply) = rig.complete_answered("1", "always").await;
        for (member, value) in code.as_object().unwrap() {
            assert_eq!(&reply[member], value, "{reply}");
        }
        assert!(said(&reply).ends_with(NOT_SAVED), "{reply}");
        assert_eq!(last.applies(), 1);
        assert!(rig.rules().is_empty());
    }
}

#[tokio::test]
async fn a_change_that_ends_before_it_is_sent_saves_no_rule_and_says_so() {
    for (stops, code) in [
        (Stops::BeforeCheck, "expired"),
        (Stops::AfterCheck, "withdrawn"),
    ] {
        let (rig, last) = asking().await;
        *last.stops.lock().unwrap() = Some(stops);
        let (_, reply) = rig.complete_answered("1", "always").await;
        assert_eq!(reply["outcome"], code, "{reply}");
        assert!(said(&reply).ends_with(NOT_SAVED), "{reply}");
        let (_, reply) = rig.complete_answered("1", "once").await;
        assert_eq!(reply, json!({"outcome": code}));
        assert_eq!(last.applies(), 0);
        assert!(rig.rules().is_empty());
    }
}
