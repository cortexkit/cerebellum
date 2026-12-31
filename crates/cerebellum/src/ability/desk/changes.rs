//! Tries every change to Calendar, Reminders and Contacts items with the real
//! helper, for a person who started it by hand and watches it.
//!
//! The run asks the desk helper for one new calendar, one new list and one new
//! group, each in an account that syncs with nothing, and names no other place
//! in any request. It takes no identifiers from its caller. Every identifier in
//! a request came back from the helper in this run, and the helper refuses all
//! others itself.
//!
//! Everything that is created is printed at once, the name even before the
//! save, so that the person can find what a crash leaves behind. A passing run
//! proves nothing about accounts that sync, such as iCloud.

use std::{
    convert::Infallible,
    io::Write,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use cerebellum_ability::{
    helper_server::pim_changes::{
        check_inspection, expected_result, ApplyArgs, ChangeRefusal, InspectReply, PimChangeRequest,
    },
    time::NaiveDate,
    Token,
};
use serde_json::{json, Value};
use tokio::time::Instant;

use super::{helper_value, line, raw_status, short_name, DeskGate, Verdict};
use crate::{
    ability::helper::Helpers,
    ability_helper::{
        change_turn::{
            ApplyFrame, ApplyOutcome, ChangeDeadline, Handoff, HandoffEnd, InspectFrame, NotSent,
        },
        PermissionStatus,
    },
    ability_source::UnitKind,
};

#[cfg(test)]
mod tests;

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;
/// How long one change may take, waiting for the helper included.
const CHANGE_LIMIT: Duration = Duration::from_secs(60);

/// The tokens that have changes, in the order of a whole run.
pub(super) const TOKENS: [Token; 3] = [Token::Calendar, Token::Reminders, Token::Contacts];

type Tried<T = ()> = Result<T, String>;

/// An item as the last change returned it.
struct Item {
    id: String,
    revision: String,
}

/// The place that this run created for one token.
struct Place {
    token: Token,
    id: String,
    /// The ids of the items that this run created there and didn't delete.
    items: Vec<String>,
}

struct Run<'a, W> {
    helpers: &'a Helpers,
    gate: DeskGate,
    /// The name of everything this run creates.
    name: String,
    now_ms: i64,
    stopped: &'a AtomicBool,
    out: &'a mut W,
}

/// Run the changes of `tokens` one after another, each in a place of its own
/// that is removed again. `stopped` ends the run after the current change.
pub(super) async fn run(
    helpers: &Helpers,
    gate: DeskGate,
    tokens: &[Token],
    now_ms: i64,
    stopped: &AtomicBool,
    out: &mut impl Write,
) -> Verdict {
    let mut run = Run {
        helpers,
        gate,
        name: format!("Cerebellum desk test {now_ms}"),
        now_ms,
        stopped,
        out,
    };
    let statuses = raw_status(gate, &helpers.for_unit(UnitKind::Pim), tokens).await?;
    if statuses
        .iter()
        .any(|row| row.status != PermissionStatus::Granted)
    {
        return Err("setup_needed");
    }
    for &token in tokens {
        let answer = run.ask(token, "desk.local_source", json!({}), json!({}));
        if let Err(reason) = answer.await {
            let name = short_name(token);
            run.say(format_args!("{name}: nothing was created: {reason}"))?;
            return Err("no account that syncs with nothing");
        }
    }
    let mut passed = true;
    for &token in tokens {
        if run.stopped() {
            break;
        }
        passed &= run.try_token(token).await;
    }
    if run.stopped() {
        Err("cancelled")
    } else if passed {
        Ok(())
    } else {
        Err("changes check failed")
    }
}

impl<W: Write> Run<'_, W> {
    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }

    fn say(&mut self, args: std::fmt::Arguments<'_>) -> Verdict {
        line(self.out, args)?;
        self.out.flush().map_err(|_| "output failed")
    }

    /// Like [`Self::say`], for output that must not stop the cleanup.
    fn try_say(&mut self, args: std::fmt::Arguments<'_>) {
        let _ = self.say(args);
    }

    /// Send one read or desk operation. A refusal by the desk operations is an
    /// error here, with the framework's error code if there is one.
    async fn ask(&self, token: Token, op: &str, args: Value, scope: Value) -> Tried<Value> {
        let helper = self.helpers.for_unit(UnitKind::Pim);
        let value = helper_value(self.gate, &helper, token, op, args, scope).await?;
        match value["refused"].as_str() {
            None => Ok(value),
            Some(reason) => Err(match (value["id"].as_str(), value["error"].as_str()) {
                (Some(id), _) => format!("{reason}, id={id}"),
                (None, Some(error)) => format!("{reason}, error={error}"),
                (None, None) => reason.to_owned(),
            }),
        }
    }

    /// Whether every change worked and the place is gone again.
    async fn try_token(&mut self, token: Token) -> bool {
        let label = short_name(token);
        let place = place_word(token);
        let name = self.name.clone();
        // If the helper ends during this save, its answer is lost. The person
        // can then still find the place by the name.
        if self
            .say(format_args!("{label}: creating the {place} “{name}”"))
            .is_err()
        {
            return false;
        }
        let created = self.ask(
            token,
            "desk.create_place",
            json!({ "name": name }),
            json!({}),
        );
        let id = created.await.and_then(|value| {
            let id = value["id"].as_str().map(str::to_owned);
            id.ok_or_else(|| "it returned no id".to_owned())
        });
        let mut created = Place {
            token,
            id: String::new(),
            items: Vec::new(),
        };
        let tried = match id {
            Ok(id) => {
                created.id = id;
                self.try_created(&mut created).await
            }
            Err(reason) => Err(format!("creating the {place}: {reason}")),
        };
        if let Err(reason) = &tried {
            self.try_say(format_args!("{label}: FAILED {reason}"));
        }
        self.clean_up(&created).await && tried.is_ok()
    }

    async fn try_created(&mut self, place: &mut Place) -> Tried {
        let label = short_name(place.token);
        let word = place_word(place.token);
        self.say(format_args!("{label}: created the {word} id={}", place.id))?;
        let mut item = None;
        for (action, fields) in steps(place.token, &self.name, self.now_ms) {
            if self.stopped() {
                return Err("cancelled".to_owned());
            }
            item = self.change(place, action, fields, item).await?;
        }
        Ok(())
    }

    /// Ask the helper to remove what it created. It keeps no notes after it
    /// was restarted, and then the person has to remove the rest.
    async fn clean_up(&mut self, place: &Place) -> bool {
        let token = place.token;
        let label = short_name(token);
        let word = place_word(token);
        let removed = self.ask(token, "desk.remove_place", json!({}), json!({}));
        match removed.await {
            Ok(value) if value["removed"] == true => {
                self.try_say(format_args!("{label}: removed the {word}"));
                true
            }
            answer => {
                let reason = answer.err().unwrap_or_else(|| "unexpected_reply".into());
                let name = self.name.clone();
                self.try_say(format_args!(
                    "{label}: NOT REMOVED ({reason}). Look for the {word} “{name}” in the app and \
                     delete it by hand{}. {word} id={} item ids={:?}",
                    if token == Token::Contacts {
                        ", then every contact with that name"
                    } else {
                        ""
                    },
                    place.id,
                    place.items,
                ));
                false
            }
        }
    }

    /// Make one change and check that a read now finds the same item.
    async fn change(
        &mut self,
        place: &mut Place,
        action: &str,
        fields: Option<Value>,
        item: Option<Item>,
    ) -> Tried<Option<Item>> {
        let token = place.token;
        let (items, key) = words(token);
        let op = format!("{items}.{action}");
        let mut input = json!({ (key): place.id });
        if let Some(item) = &item {
            input["id"] = json!(item.id);
            input["revision"] = json!(item.revision);
        }
        if let Some(fields) = fields {
            input["fields"] = fields;
        }
        let failed = |reason: String| format!("{op}: {reason}");
        let scope = json!({ (key): [place.id] });
        let outcome = self.apply(token, &op, input, &scope).await;
        let (id, revision, added_alerts) = match outcome.map_err(failed)? {
            ApplyOutcome::Done {
                id,
                revision,
                added_alerts,
            } => (id, revision, added_alerts),
            ApplyOutcome::Refused(code) => return Err(failed(refusal(code))),
            #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
            ApplyOutcome::NotesAppended { id, revision, .. } => (id, Some(revision), false),
            ApplyOutcome::Uncertain => {
                return Err(failed("uncertain, so it may have been saved".into()));
            }
        };
        place
            .items
            .retain(|known| item.as_ref().is_none_or(|item| item.id != *known));
        if revision.is_some() {
            place.items.push(id.clone());
        }
        let alert = if added_alerts { ", alert added" } else { "" };
        self.say(format_args!("{op}: done id={id}{alert}"))?;

        let get = format!("{items}.get");
        let read = self.ask(token, &get, json!({ "id": id }), scope).await;
        match (revision, read) {
            (Some(revision), Ok(read))
                if read["item"]["id"] == *id && read["item"]["revision"] == *revision =>
            {
                Ok(Some(Item { id, revision }))
            }
            (None, Err(reason)) if reason == "ability_item_not_found" => Ok(None),
            (Some(_), Ok(_)) => Err(failed("a read finds another revision".into())),
            (None, Ok(_)) => Err(failed("a read still finds the item".into())),
            (_, Err(reason)) => Err(failed(format!("the read after it: {reason}"))),
        }
    }

    /// Send one change as `ck-cerebellum` sends it: read the item, work out the
    /// result, then save once. There is no person's approval, no permission
    /// check and no journal entry, because the person started this run.
    async fn apply(
        &self,
        token: Token,
        op: &str,
        input: Value,
        scope: &Value,
    ) -> Tried<ApplyOutcome> {
        let inspect = PimChangeRequest::Inspect {
            token,
            op: op.into(),
            args: input.clone(),
            scope: scope.clone(),
        };
        let (change, bound) = inspect.decode().map_err(refusal)?;
        let gate = (self.gate)();
        let deadline = ChangeDeadline::new(Instant::now() + CHANGE_LIMIT);
        let turn = self.helpers.change_turns().take(deadline, &*gate);
        let session = turn.await.map_err(debug)?.open_session(&*gate);
        let mut session = session.await.map_err(debug)?;
        let frame = InspectFrame::new(&inspect).map_err(debug)?;
        let approved = match session.inspect(&frame, &*gate).await.map_err(debug)? {
            InspectReply::Inspected { inspection } => *inspection,
            InspectReply::Refused { code } => return Err(refusal(code)),
        };
        check_inspection(&change, &bound, &approved).map_err(refusal)?;
        let expected = expected_result(&change, &approved);
        let expected = expected.map_err(|refuse| refusal(refuse.into()))?;
        let apply = PimChangeRequest::Apply {
            token,
            op: op.into(),
            args: Box::new(ApplyArgs {
                input,
                expected,
                approved,
            }),
            scope: scope.clone(),
        };
        let frame = ApplyFrame::new(&apply).map_err(debug)?;
        let commit = async { Ok::<_, Infallible>(NoWithdrawals) };
        match session.apply(frame, commit).await {
            Ok(outcome) => Ok(outcome),
            Err(NotSent::Stopped(stop)) => Err(debug(stop)),
            Err(NotSent::Commit(never)) => match never {},
        }
    }
}

/// No permission stands behind these changes that somebody could withdraw.
struct NoWithdrawals;

impl Handoff for NoWithdrawals {
    fn ended(self, _: HandoffEnd) {}
}

fn debug(error: impl std::fmt::Debug) -> String {
    format!("not sent: {error:?}")
}

fn refusal(code: ChangeRefusal) -> String {
    let code = json!(code);
    format!("refused: {}", code.as_str().unwrap_or("unknown"))
}

fn place_word(token: Token) -> &'static str {
    match token {
        Token::Calendar => "calendar",
        Token::Reminders => "list",
        _ => "group",
    }
}

/// What the operations start with, and the name of the place in a request.
fn words(token: Token) -> (&'static str, &'static str) {
    match token {
        Token::Calendar => ("events", "calendar"),
        Token::Reminders => ("reminders", "list"),
        _ => ("contacts", "group"),
    }
}

/// The changes to try in order, each with its fields. All of them concern the
/// item of the last create. Together they use all eleven operations.
fn steps(token: Token, name: &str, now_ms: i64) -> Vec<(&'static str, Option<Value>)> {
    // The next full hour, a day from now.
    let start = (now_ms.div_euclid(HOUR_MS) + 25) * HOUR_MS;
    let date = |days: i64| {
        // Day 719,163 of the common era is 1 January 1970.
        i32::try_from(now_ms.div_euclid(DAY_MS) + days + 719_163)
            .ok()
            .and_then(NaiveDate::from_num_days_from_ce_opt)
            .map(|date| date.to_string())
    };
    let notes = "First line\nSecond line";
    let edited = format!("{name}, edited");
    match token {
        Token::Calendar => vec![
            (
                "create",
                Some(
                    json!({"title": name, "location": "Desk test room", "notes": notes,
                    "start_ms": start, "end_ms": start + HOUR_MS}),
                ),
            ),
            ("edit", Some(json!({"title": edited, "notes": null}))),
            // The id of an event contains its time, so it changes here.
            (
                "edit",
                Some(json!({"start_ms": start + DAY_MS, "end_ms": start + DAY_MS + 2 * HOUR_MS})),
            ),
            ("edit", Some(json!({ "location": null }))),
            ("delete", None),
            (
                "create",
                Some(json!({"title": name, "start_date": date(3), "end_date": date(4)})),
            ),
            (
                "edit",
                Some(json!({"start_date": date(5), "end_date": date(7)})),
            ),
            ("delete", None),
        ],
        Token::Reminders => vec![
            (
                "create",
                Some(json!({"title": name, "notes": notes, "due_ms": start})),
            ),
            ("complete", None),
            ("reopen", None),
            (
                "edit",
                Some(json!({"title": edited, "notes": null, "due_ms": start + DAY_MS})),
            ),
            ("edit", Some(json!({ "due_ms": null }))),
            ("delete", None),
        ],
        _ => vec![
            (
                "create",
                Some(json!({"given_name": name, "family_name": "Example",
                    "organization": "Desk test",
                    "phones": [{"label": "work", "value": "+1 202 555 0101"}],
                    "emails": [{"label": "work", "value": "desk@example.com"}],
                    "addresses": [address("1 Main Street")]})),
            ),
            (
                "edit",
                Some(
                    json!({"family_name": null, "organization": "Desk test, edited",
                    "phones": [{"label": "home", "value": "+1 202 555 0199"}], "emails": []}),
                ),
            ),
            (
                "edit",
                Some(json!({"addresses": [address("2 Main Street")]})),
            ),
            ("delete", None),
        ],
    }
}

fn address(street: &str) -> Value {
    json!({"label": "home", "street": street, "city": "Town", "region": "Region",
        "postal_code": "12345", "country": "Canada"})
}
