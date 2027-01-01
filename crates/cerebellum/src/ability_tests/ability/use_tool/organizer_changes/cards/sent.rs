//! The real steps from the answer, or a standing rule, to the result: the
//! turn, the last look at the item, the commit and the one `apply`.

use std::time::Duration;

use tokio::time::Instant;

use super::*;
use crate::test_support::HANG_GUARD;
use cerebellum_ability_service::for_tests::organizer::{hold_turn, HeldTurn};

/// How long an `apply` may take, so it must start that much before the call has
/// to be answered.
pub(super) const SOURCE: Duration = Duration::from_secs(10);

/// The Mac of [`super::super::rig`] with an Approvals service that shows
/// complete texts. The one reminder has been read.
pub(super) async fn ready() -> Rig {
    ready_with(|_| ()).await
}

pub(super) async fn ready_with(prepare: impl FnOnce(&mut Rig)) -> Rig {
    let mut rig = rig();
    prepare(&mut rig);
    rig.approval_features(true, true);
    rig.list(&[reminder("1", &[])]).await;
    rig.inspect_replies(inspected_task("1"));
    rig
}

impl Rig {
    pub(super) fn applies(&self) -> Vec<Value> {
        let frames = self.helper.frames.lock().unwrap();
        let applies = frames.iter().filter(|frame| frame["method"] == "apply");
        applies.cloned().collect()
    }

    pub(super) fn on_apply(&self, on_apply: OnApply) {
        *self.helper.on_apply.lock().unwrap() = on_apply;
    }

    pub(super) fn helpers_started(&self) -> usize {
        self.helper.starts.load(Ordering::SeqCst)
    }

    /// Run this once, while the last look at the item is waiting for its reply.
    fn at_the_last_look(&self, run: impl Fn() + Send + 'static) {
        let looks = AtomicUsize::new(0);
        *self.helper.during_inspect.lock().unwrap() = Some(Box::new(move || {
            if looks.fetch_add(1, Ordering::SeqCst) == 1 {
                run();
            }
        }));
    }

    /// The typed activity outcomes of the changes.
    fn rows(&self) -> Vec<Value> {
        let export = self.planes.activity_lines_for_test();
        assert!(!export.contains("private-"), "{export}");
        activity_endings(&export, &[COMPLETE])
    }

    pub(super) async fn take_turn(&self) -> HeldTurn {
        let turns = self
            .planes
            .management
            .abilities
            .abilities
            .change_turns()
            .unwrap();
        let deadline = Instant::now() + 6 * SOURCE;
        let terminal = TerminalArbiter::new(request(json!({})));
        hold_turn(turns, deadline, &terminal).await.unwrap()
    }

    /// Complete the reminder with this call key.
    async fn complete_keyed(&self, key: &str) -> Value {
        let input = task("home", "1");
        self.call(CHANNEL, REMINDERS, COMPLETE, input, Some(key))
            .await
            .1
    }

    /// Complete the reminder in a call that must be answered by `end`.
    pub(super) async fn complete_by(&self, end: Instant) -> Value {
        let body = json!({"name": ABILITY_USE, "call_key": "limited", "arguments": {
            "ability": REMINDERS, "action": COMPLETE, "input": task("home", "1")}});
        let body = serde_json::to_vec(&body).unwrap();
        let flags = crate::control_flags();
        let frame = Frame::build(FrameType::Request, flags, CHANNEL, 1, 8, body).unwrap();
        let (writer, mut outgoing) = mpsc::channel(8);
        let (proxy, frames) = mpsc::channel(8);
        let planes = self.planes.clone();
        let terminal = Arc::new(TerminalArbiter::new(frame.clone()));
        crate::run_arbitrated_route(
            async move { crate::handle_keyed_tool_request(frame, &proxy, &planes).await },
            frames,
            writer,
            self.planes.clone(),
            self.planes.cancellations.register((CHANNEL, 1, 8)),
            Arc::new(self.planes.health.enter_request()),
            terminal,
            end,
            end,
        )
        .await;
        let reply = tokio::time::timeout(HANG_GUARD, outgoing.recv()).await;
        serde_json::from_slice(&reply.unwrap().unwrap().body).unwrap()
    }

    /// Nothing was sent, and the turn and a healthy helper are free at once.
    pub(super) async fn assert_not_sent(&self) {
        assert!(self.applies().is_empty());
        let turn = tokio::time::timeout(HANG_GUARD, self.take_turn()).await;
        drop(turn.unwrap());
        assert_eq!(self.helpers_started(), 1);
    }
}

#[tokio::test]
async fn organizer_apply_does_not_depend_on_the_activity_writer() {
    use cerebellum_core::activity::{ActivityLog, Code, Place, Who};
    use std::{io, sync::mpsc as signal};

    struct Sink(signal::Sender<()>, Option<signal::Receiver<()>>);
    impl io::Write for Sink {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            let _ = self.0.send(());
            match &self.1 {
                Some(release) => {
                    let _ = release.recv();
                    Ok(data.len())
                }
                None => Err(io::Error::other("activity cannot be saved")),
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    for hung in [false, true] {
        let (writing, started) = signal::channel();
        let (_release, wait) = signal::channel();
        let guard = crate::test_support::HANG_GUARD;
        let rig = ready_with(|rig| {
            rig.f.planes.activity =
                ActivityLog::with_test_writer(Sink(writing, hung.then_some(wait)));
            rig.planes.activity.note(
                Who::module(None),
                Code::new("control"),
                Place::unknown(),
                Code::new("ok"),
            );
            started.recv_timeout(guard).unwrap();
        })
        .await;
        let (_, reply) = tokio::time::timeout(guard, rig.complete_answered("1", "once"))
            .await
            .unwrap();
        assert_eq!(reply["result"]["status"], "done", "{reply}");
        assert_eq!(rig.applies().len(), 1);
    }
}

#[tokio::test]
async fn organizer_apply_is_refused_when_the_keyed_call_cannot_be_saved() {
    use crate::journal::call_records::{CallRecordError, CallRecordStorage, CallRecords};

    struct Unwritable;
    impl CallRecordStorage for Unwritable {
        fn load(&self) -> Result<Option<Vec<u8>>, CallRecordError> {
            Ok(None)
        }
        fn append(&self, _: &[u8]) -> Result<(), CallRecordError> {
            Err(CallRecordError::WriteFailed("no space for the key".into()))
        }
        fn replace(&self, bytes: &[u8]) -> Result<(), CallRecordError> {
            self.append(bytes)
        }
    }

    let mut rig = ready().await;
    rig.f.planes.calls = Arc::new(CallRecords::open(
        Box::new(Unwritable),
        crate::wall_clock_ms(),
    ));
    let (kind, reply) = rig
        .call(CHANNEL, REMINDERS, COMPLETE, task("home", "1"), Some("key"))
        .await;
    assert_eq!(kind, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "call_record_unavailable", "{reply}");
    assert!(rig.cards().is_empty());
    assert!(rig.applies().is_empty());
}

#[tokio::test]
async fn an_approved_change_is_recorded_and_sent_once_with_the_facts_of_the_last_look() {
    let rig = ready().await;
    // The only fact that may differ from what the card was made from.
    let fresh = with_name(inspected_task("1"), "no");
    let (card, reply) = rig
        .answered(rig.complete_keyed("key"), |card| {
            rig.inspect_replies(fresh.clone());
            chosen(card, "once")
        })
        .await;
    assert_eq!(
        reply["result"],
        json!({"status": "done", "id": "task", "revision": "2"}),
        "{reply}"
    );
    let applies = rig.applies();
    let [apply] = applies.as_slice() else {
        panic!("one apply: {applies:?}");
    };
    assert_eq!(apply["op"], COMPLETE);
    assert_eq!(apply["scope"], json!({"list": ["home", "work"]}));
    assert_eq!(apply["args"]["input"], task("home", "1"));
    assert_eq!(apply["args"]["approved"], fresh["inspection"]);
    let expected = &apply["args"]["expected"]["values"]["values"];
    assert_eq!(expected["done"], true);
    assert_eq!(rig.inspections(), 2);
    assert_eq!(rig.helpers_started(), 1);

    let rows = rig.rows();
    assert_eq!(rows.len(), 1, "one activity outcome: {rows:?}");
    assert_eq!(rows[0]["how"], "done");
    let log = rig.planes.activity_lines_for_test();
    assert!(!log.contains(card["requester_ref"].as_str().unwrap()));

    assert_eq!(rig.complete_keyed("key").await, reply);
    assert_eq!(rig.applies().len(), 1);
}

#[tokio::test]
async fn a_change_under_a_rule_is_sent_without_a_card() {
    let rig = ready().await;
    let rule = rig.save_complete_rule();
    assert_eq!(rig.complete("1").await["result"]["status"], "done");
    assert!(rig.cards().is_empty());
    assert_eq!(rig.applies().len(), 1);
    let rows = rig.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["how"], "done");
    assert!(!rig.planes.activity_lines_for_test().contains(&rule.id));
}

/// Whether removals from other devices are up to date matters only for a rule.
#[tokio::test]
async fn a_rule_needs_current_revocations_at_the_commit_and_at_the_handoff() {
    for by_rule in [true, false] {
        for at_handoff in [false, true] {
            // The planes own the hooks, so a hook must not own the planes.
            let planes = Arc::new(Mutex::new(std::sync::Weak::new()));
            let known = planes.clone();
            let begin = move || {
                let management: Arc<crate::management::ManagementPlane> =
                    known.lock().unwrap().upgrade().unwrap();
                management.agent_grants().revoke_drain.begin();
            };
            let at_commit = at_handoff.then(|| Arc::new(begin.clone()) as Arc<_>);
            let rig = ready_with(|rig| {
                cerebellum_ability_service::for_tests::ability::set_after_change_commit(
                    &mut rig.management().abilities,
                    at_commit,
                );
            })
            .await;
            *planes.lock().unwrap() = Arc::downgrade(&rig.planes.management);
            if !at_handoff {
                rig.at_the_last_look(begin);
            }
            if by_rule {
                rig.save_complete_rule();
                rig.assert_refused("1", "withdrawn").await;
                rig.assert_not_sent().await;
                let committed = rig.planes.activity_lines_for_test().lines().any(|line| {
                    let row: Value = serde_json::from_str(line).unwrap();
                    row["do"] == "begin" && row["what"] == COMPLETE
                });
                assert_eq!(committed, at_handoff);
            } else {
                let (_, reply) = rig.complete_answered("1", "once").await;
                assert_eq!(reply["result"]["status"], "done", "{reply}");
            }
        }
    }
}

#[tokio::test]
async fn whatever_ends_the_permission_before_the_handoff_refuses_the_change() {
    for case in [
        "off and on",
        "rule removed",
        "grant removed",
        "another connection",
    ] {
        let rig = ready().await;
        let rule = (case == "rule removed").then(|| rig.save_complete_rule().id);
        let by_rule = rule.is_some();
        let changes = rig.changes().clone();
        let grants = rig
            .planes
            .management
            .abilities
            .ability_grants
            .clone()
            .unwrap();
        let routes = rig.planes.routes.clone();
        let all = [REMINDERS, CONTACTS, CALENDAR].map(|ability| rig.grant(ability));
        rig.at_the_last_look(move || match case {
            "off and on" => {
                turn_off(&changes);
                turn_on(&changes, &all);
            }
            "rule removed" => {
                let rule = rule.as_ref().unwrap();
                assert!(changes.remove_rule(rule).unwrap());
            }
            "grant removed" => {
                grants.revoke(AGENT, REMINDERS).unwrap().unwrap();
            }
            _ => {
                // The same Fonso connects again at the same address.
                let facts = routes.remove(CHANNEL, 1).unwrap();
                routes.insert(CHANNEL, 1, facts);
            }
        });
        let reply = if by_rule {
            rig.complete("1").await
        } else {
            rig.complete_answered("1", "once").await.1
        };
        assert_eq!(reply["outcome"], "withdrawn", "{case}: {reply}");
        rig.assert_not_sent().await;
        assert_eq!(rig.rows().len(), 1, "{case}: only the final row");
    }
}

#[tokio::test]
async fn a_change_that_differs_at_the_last_look_is_not_sent_and_holds_up_nothing() {
    for (fresh, code) in [
        (inspected_task("2"), "item_changed"),
        (refused("item_not_found"), "item_not_found"),
    ] {
        let rig = ready().await;
        let (_, reply) = rig
            .answered(rig.complete("1"), |card| {
                rig.inspect_replies(fresh);
                chosen(card, "always")
            })
            .await;
        assert_eq!(reply["outcome"], code, "{reply}");
        assert!(said(&reply).ends_with(NOT_SAVED), "{reply}");
        rig.assert_not_sent().await;
        rig.inspect_replies(inspected_task("1"));
        let (_, reply) = rig.complete_answered("1", "once").await;
        assert_eq!(reply["result"]["status"], "done", "{reply}");
        assert_eq!(rig.helpers_started(), 1);
    }
}

#[tokio::test]
async fn only_a_valid_done_or_refused_reply_settles_a_sent_change() {
    for (on_apply, outcome) in [
        (OnApply::Reply(refused("not_saved")), "not_saved"),
        (OnApply::Reply(refused("item_changed")), "item_changed"),
        (OnApply::Reply(json!({"status": "unknown"})), "uncertain"),
        (OnApply::Reply(json!({"status": "done"})), "uncertain"),
        (OnApply::Error, "uncertain"),
        (OnApply::Malformed, "uncertain"),
        (OnApply::Exits, "uncertain"),
    ] {
        let rig = ready().await;
        rig.on_apply(on_apply);
        let change = rig.complete_keyed("key");
        let (_, reply) = rig.answered(change, |card| chosen(card, "always")).await;
        if outcome == "uncertain" {
            assert_eq!(reply["result"], json!({"status": "uncertain"}), "{reply}");
            assert_eq!(reply["effect_status"], "effect_indeterminate");
        } else {
            assert_eq!(reply["outcome"], outcome, "{reply}");
        }
        assert!(said(&reply).ends_with(NOT_SAVED), "{reply}");
        assert!(rig.rules().is_empty());
        let rows = rig.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["how"], outcome);

        // Neither a resend nor another helper process repeats the change.
        assert_eq!(rig.complete_keyed("key").await, reply);
        rig.on_apply(OnApply::default());
        let (_, next) = rig.complete_answered("1", "once").await;
        assert_eq!(next["result"]["status"], "done", "{next}");
        assert_eq!(rig.applies().len(), 2);
        let replaced = usize::from(outcome == "uncertain");
        assert_eq!(rig.helpers_started(), 1 + replaced);
    }
}

#[tokio::test]
async fn a_change_too_large_to_send_whole_asks_nobody() {
    let rig = ready().await;
    // The card for a new title doesn't show the notes, but the helper compares
    // them.
    let mut inspected = inspected_task("1");
    let before = &mut inspected["inspection"]["subject"]["before"]["values"];
    before["notes"] = json!("private-notes ".repeat(10_000));
    rig.inspect_replies(inspected);
    let mut input = task("home", "1");
    input["fields"] = json!({"title": "private-new"});
    let reply = rig.change(REMINDERS, "reminders.edit", input).await;
    assert_eq!(reply["outcome"], "preview_too_large", "{reply}");
    assert!(rig.cards().is_empty());
    assert_eq!(rig.inspections(), 1);
    rig.assert_not_sent().await;
}

#[tokio::test]
async fn a_change_still_waiting_at_the_last_moment_to_start_expires() {
    let rig = ready().await;
    rig.save_complete_rule();
    let running = rig.take_turn().await;
    let end = Instant::now() + SOURCE + Duration::from_secs(2);
    let reply = rig.complete_by(end).await;
    assert_eq!(reply["outcome"], "expired", "{reply}");
    assert!(
        Instant::now() < end,
        "it waited for the call's own deadline"
    );
    assert_eq!(rig.inspections(), 1);
    drop(running);
    rig.assert_not_sent().await;
}

#[tokio::test]
async fn a_change_that_is_too_late_after_its_commit_was_never_sent() {
    let call_ends = Arc::new(std::sync::OnceLock::<Instant>::new());
    let known = call_ends.clone();
    let rig = ready_with(|rig| {
        cerebellum_ability_service::for_tests::ability::set_after_change_commit(
            &mut rig.management().abilities,
            Some(Arc::new(move || {
                let last_start = *known.get().unwrap() - SOURCE;
                let left = last_start.saturating_duration_since(Instant::now());
                assert!(!left.is_zero(), "the change got to its commit in time");
                std::thread::sleep(left);
            })),
        );
    })
    .await;
    rig.save_complete_rule();
    // Only the call itself has to get to its commit in time, not the setup.
    let end = Instant::now() + SOURCE + Duration::from_secs(4);
    call_ends.set(end).unwrap();
    let reply = rig.complete_by(end).await;
    assert_eq!(reply["outcome"], "expired", "{reply}");
    rig.assert_not_sent().await;
    let rows = rig.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["how"], "expired");
    let calls = &rig.planes.calls;
    let Lookup::Own(record) = calls.lookup_exact("reserved:prefrontal", "limited") else {
        panic!("a keyed change has a call record");
    };
    assert_eq!(record.state, CallState::Replied);
}

/// The person's answer also gave a standing approval, which is saved only
/// after a change that was made.
#[tokio::test]
async fn a_worker_that_fails_after_the_commit_also_says_what_became_of_the_approval() {
    for choice in ["once", "always"] {
        let rig = ready_with(|rig| {
            cerebellum_ability_service::for_tests::ability::set_after_change_commit(
                &mut rig.management().abilities,
                Some(Arc::new(|| panic!("the worker failed"))),
            );
        })
        .await;
        let (_, reply) = rig.complete_answered("1", choice).await;
        assert_eq!(reply["result"]["status"], "uncertain", "{reply}");
        let mentioned = said(&reply).ends_with(NOT_SAVED);
        assert_eq!(mentioned, choice == "always", "{reply}");
        assert!(rig.applies().is_empty());
    }
}
