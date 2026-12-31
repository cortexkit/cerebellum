use super::*;
use crate::cingulate_client::desk::{AbilityAnswers, DeskSession};
use crate::cingulate_client::features::CingulateFeatures;
use cerebellum_core::dispatch::InFlightGuard;
use std::collections::VecDeque;
use std::sync::Mutex;
use tokio::sync::oneshot;

struct Open {
    own: bool,
    offer: Option<bool>,
    check: Option<Box<dyn FnOnce() + Send>>,
}

impl Open {
    fn new(own: bool, offer: Option<bool>) -> Self {
        Self {
            own,
            offer,
            check: None,
        }
    }
}

struct Opener {
    replies: Arc<ScriptedCingulate>,
    opens: Mutex<VecDeque<Open>>,
    dropped: Arc<AtomicUsize>,
}

impl Opener {
    fn new(replies: &Arc<ScriptedCingulate>, opens: impl Into<VecDeque<Open>>) -> Arc<Self> {
        Arc::new(Self {
            replies: Arc::clone(replies),
            opens: Mutex::new(opens.into()),
            dropped: Arc::new(AtomicUsize::new(0)),
        })
    }

    async fn route(&self, live: Option<&LiveCall>) -> Result<Box<dyn CingulateRoute>, CallError> {
        let Open { own, offer, check } = self.opens.lock().unwrap().pop_front().unwrap();
        assert_eq!(own, live.is_none(), "opened the wrong route");
        if let Some(check) = check {
            check();
        }
        let route = match live {
            Some(live) => self.replies.open(live).await?,
            None => self.replies.open_own().await?,
        };
        Ok(Box::new(ObservedRoute(route, offer, self.dropped.clone())))
    }
}

impl CingulateOpener for Opener {
    fn open<'a>(
        &'a self,
        live: &'a LiveCall,
    ) -> BoxFuture<'a, Result<Box<dyn CingulateRoute>, CallError>> {
        Box::pin(self.route(Some(live)))
    }

    fn open_own(&self) -> BoxFuture<'_, Result<Box<dyn CingulateRoute>, CallError>> {
        Box::pin(self.route(None))
    }

    fn features(&self) -> BoxFuture<'_, Option<CingulateFeatures>> {
        self.replies.features()
    }
}

struct ObservedRoute(Box<dyn CingulateRoute>, Option<bool>, Arc<AtomicUsize>);

impl CingulateRoute for ObservedRoute {
    fn features(&self) -> Option<CingulateFeatures> {
        self.1.map(|own_cards| CingulateFeatures {
            own_cards,
            ..Default::default()
        })
    }

    fn call<'a>(
        &'a mut self,
        method: &'a str,
        params: Value,
    ) -> BoxFuture<'a, Result<Value, CallError>> {
        self.0.call(method, params)
    }
}

impl Drop for ObservedRoute {
    fn drop(&mut self) {
        self.2.fetch_add(1, Ordering::SeqCst);
    }
}

async fn live(planes: &Planes) -> (Arc<InFlightGuard>, LiveCall) {
    let guard = Arc::new(planes.health.enter_request());
    let live = crate::call_context::ROUTE_GUARD
        .scope(guard.clone(), async {
            live_call_on(&facts(), planes, (1, 1)).unwrap()
        })
        .await;
    (guard, live)
}

fn named(id: &str, kind: CardKind) -> RaisedCard {
    RaisedCard {
        elicitation_id: id.into(),
        ..card(kind)
    }
}

fn empty_page() -> Reply {
    Reply::Result(json!({"records":[], "cursor":7}))
}

fn pending(id: &str) -> Value {
    json!({"elicitation_id":id,"state":"pending"})
}

fn controlled() -> (oneshot::Receiver<()>, oneshot::Sender<Value>, Reply) {
    let (called, entered) = oneshot::channel();
    let (send, reply) = oneshot::channel();
    (entered, send, Reply::Controlled { called, reply })
}

#[tokio::test]
async fn own_ack_clears_only_the_marks_between_open_and_sweep() {
    for (read_ok, ack_ok) in [(true, true), (true, false), (false, false)] {
        let script = ScriptedCingulate::new();
        let opener = Opener::new(&script, []);
        let (planes, _dir, _) = planes(
            &[
                card(CardKind::AppControl),
                named("before", CardKind::AbilityTurnOn),
                named("opening", CardKind::AbilityTurnOn),
                named("sweeping", CardKind::AbilityTurnOn),
                named("reading", CardKind::AbilityTurnOn),
            ],
            opener.clone(),
        );
        planes
            .consent_drain
            .register(CardKind::AppControl, Effects::new(false));
        let desk = &planes.consent;
        desk.mark_applied("before").unwrap();
        let opening = desk.clone();
        opener.opens.lock().unwrap().push_back(Open {
            check: Some(Box::new(move || {
                opening.mark_applied("opening").unwrap();
            })),
            ..Open::new(true, Some(true))
        });
        let (sweeping, sweep_reply, sweep) = controlled();
        let (reading, read_reply, read) = controlled();
        script
            .then(wire::CONSENT_GET, sweep)
            .then(
                wire::CONSENT_WITHDRAW,
                Reply::Refused("elicitation_not_found"),
            )
            .then(wire::CONSENT_ANSWERS, read);
        if read_ok {
            script.then(
                wire::CONSENT_ACK,
                if ack_ok {
                    Reply::Result(json!({}))
                } else {
                    Reply::Transport
                },
            );
        }
        let pass = planes.consent_drain.run_own(desk, None, None, None);
        let mark = async {
            sweeping.await.unwrap();
            desk.mark_applied("sweeping").unwrap();
            sweep_reply.send(pending("el_1")).unwrap();
            reading.await.unwrap();
            desk.mark_applied("reading").unwrap();
            read_reply
                .send(if read_ok {
                    json!({"records":[],"cursor":7})
                } else {
                    json!({})
                })
                .unwrap();
        };
        let (result, ()) = tokio::time::timeout(HANG_GUARD, async { tokio::join!(pass, mark) })
            .await
            .unwrap();
        if ack_ok {
            assert_eq!(result.unwrap().unwrap().acked, Some(7));
        } else if read_ok {
            assert!(result.unwrap().unwrap().acked.is_none());
        } else {
            assert!(matches!(result, Err(Ending::DeliveryFailed)));
        }
        let mut marks = desk.settled_in_calls();
        marks.sort();
        assert_eq!(
            marks,
            if ack_ok {
                vec!["reading", "sweeping"]
            } else {
                vec!["before", "opening", "reading", "sweeping"]
            }
        );
    }
}

#[tokio::test]
async fn downgrade_falls_back_but_an_unreadable_offer_does_not() {
    for offer in [Some(false), None] {
        let script = ScriptedCingulate::new();
        script.offer_own_cards(true);
        let mut opens = VecDeque::from([Open::new(true, offer)]);
        if offer.is_some() {
            opens.push_back(Open::new(false, offer));
            script
                .then(wire::CONSENT_ANSWERS, empty_page())
                .then(wire::CONSENT_ACK, Reply::Result(json!({})));
        }
        let opener = Opener::new(&script, opens);
        let (planes, _dir, _) = planes(&[card(CardKind::LoginImport)], opener.clone());
        assert!(planes.consent.peer_features().await.unwrap().own_cards);
        script.report_features(None);
        assert!(planes.consent.peer_features().await.is_none());
        assert!(planes.consent.reads_own_cards());
        let (_guard, live) = live(&planes).await;
        let result = planes.consent_drain.run(&planes.consent, &live).await;
        if offer.is_some() {
            assert_eq!(result.unwrap().acked, Some(7));
            assert_eq!(script.methods(), [wire::CONSENT_ANSWERS, wire::CONSENT_ACK]);
            assert!(!planes.consent.reads_own_cards());
        } else {
            assert!(matches!(result, Err(Ending::DeliveryFailed)));
            assert!(script.methods().is_empty());
            assert!(planes.consent.reads_own_cards());
        }
        assert!(opener.opens.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn upgrade_drops_the_session_and_its_lock_and_does_not_retry_a_second_downgrade() {
    for own_still_offered in [true, false] {
        let script = ScriptedCingulate::new();
        if own_still_offered {
            script
                .then(wire::CONSENT_ANSWERS, empty_page())
                .then(wire::CONSENT_ACK, Reply::Result(json!({})));
        }
        let opener = Opener::new(&script, [Open::new(false, Some(true))]);
        let (planes, _dir, _) = planes(&[card(CardKind::LoginImport)], opener.clone());
        let (_guard, live) = live(&planes).await;
        let settling = planes.consent.settlement_lock(live.session());
        let dropped = opener.dropped.clone();
        opener.opens.lock().unwrap().push_back(Open {
            check: Some(Box::new(move || {
                assert_eq!(dropped.load(Ordering::SeqCst), 1);
                assert!(settling.try_lock().is_ok());
            })),
            ..Open::new(true, Some(own_still_offered))
        });
        let result = planes
            .consent_drain
            .run(&planes.consent, &live)
            .await
            .unwrap();
        assert_eq!(result.acked, own_still_offered.then_some(7));
        assert!(result.failed.is_empty() && result.applied.is_empty());
        if own_still_offered {
            assert_eq!(script.calls()[0].1, wire::own_answers_params(0));
        } else {
            assert!(script.methods().is_empty());
        }
        assert!(opener.opens.lock().unwrap().is_empty());
    }
}

struct NoAbilityAnswers;

impl AbilityAnswers for NoAbilityAnswers {
    fn allow<'a>(
        &'a self,
        _: &'a mut DeskSession<'_>,
        _: &'a RaisedCard,
    ) -> BoxFuture<'a, Result<Option<bool>, ApplyFailed>> {
        panic!("the feed contains no ability answers")
    }

    fn non_allow(&self, _: &RaisedCard) -> Result<(), ApplyFailed> {
        panic!("the feed contains no ability answers")
    }

    fn acknowledged(&self, _: &str) {
        panic!("the feed contains no ability answers")
    }
}

#[tokio::test]
async fn session_sweeps_ability_only_with_a_handler_and_aborts_on_sweep_error() {
    for with_handler in [false, true] {
        let script = ScriptedCingulate::new();
        if with_handler {
            script.then(wire::CONSENT_GET, Reply::Transport);
        } else {
            script
                .then(wire::CONSENT_ANSWERS, empty_page())
                .then(wire::CONSENT_ACK, Reply::Result(json!({})));
        }
        let (planes, _dir, _) = planes(
            &[
                card(CardKind::AbilityTurnOn),
                named("login", CardKind::LoginImport),
            ],
            Arc::new(script.clone()),
        );
        planes
            .consent_drain
            .register(CardKind::AbilityTurnOn, Effects::new(false));
        let (_guard, live) = live(&planes).await;
        let ability = with_handler.then_some(&NoAbilityAnswers as &dyn AbilityAnswers);
        let result = planes
            .consent_drain
            .run_with_ability(&planes.consent, &live, None, ability)
            .await;
        if with_handler {
            assert!(matches!(result, Err(Ending::DeliveryFailed)));
            assert_eq!(script.methods(), [wire::CONSENT_GET]);
            assert_eq!(script.calls()[0].1["elicitation_id"], "el_1");
        } else {
            assert_eq!(result.unwrap().acked, Some(7));
            assert_eq!(script.methods(), [wire::CONSENT_ANSWERS, wire::CONSENT_ACK]);
        }
    }
}

#[tokio::test]
async fn own_sweep_skips_ability_and_continues_after_an_error_but_returns_a_read_error() {
    // Whichever app card the registry visits first fails. The other must still be swept.
    for (with_handler, read_ok, contains_failed) in [
        (false, true, true),
        (true, true, false),
        (true, false, false),
    ] {
        let script = ScriptedCingulate::new();
        script.offer_own_cards(true);
        let (reading, send_read, read) = controlled();
        script
            .then(wire::CONSENT_GET, Reply::Transport)
            .then(wire::CONSENT_GET, Reply::Refused("elicitation_not_found"))
            .then(wire::CONSENT_ANSWERS, read);
        if read_ok && !contains_failed {
            script.then(wire::CONSENT_ACK, Reply::Result(json!({})));
        }
        let (planes, _dir, _) = planes(
            &[
                card(CardKind::AbilityTurnOn),
                named("app_one", CardKind::AppControl),
                named("app_two", CardKind::AppControl),
            ],
            Arc::new(script.clone()),
        );
        planes
            .consent_drain
            .register(CardKind::AbilityTurnOn, Effects::new(false));
        planes
            .consent_drain
            .register(CardKind::AppControl, Effects::new(false));
        let desk = &planes.consent;
        let ability = with_handler.then_some(&NoAbilityAnswers as &dyn AbilityAnswers);
        let read = async {
            reading.await.unwrap();
            let calls = script.calls();
            let failed = calls[0].1["elicitation_id"].as_str().unwrap().to_owned();
            let good = calls[1].1["elicitation_id"].as_str().unwrap();
            assert!(failed.starts_with("app_") && good.starts_with("app_") && failed != good);
            assert!(desk.raised(good).is_none());
            let records = if contains_failed {
                vec![
                    json!({"elicitation_id":failed,"state":"answered","answered_choice_id":"allow"}),
                ]
            } else {
                Vec::new()
            };
            send_read
                .send(if read_ok {
                    json!({"records":records,"cursor":7})
                } else {
                    json!({})
                })
                .unwrap();
            failed
        };
        if contains_failed {
            script.then(wire::CONSENT_ACK, Reply::Result(json!({})));
        }
        let (result, failed) = tokio::time::timeout(HANG_GUARD, async {
            tokio::join!(
                planes.consent_drain.run_own(desk, None, None, ability),
                read
            )
        })
        .await
        .unwrap();
        if read_ok {
            assert_eq!(result.unwrap().unwrap().failed, [failed]);
        } else {
            assert!(matches!(result, Err(Ending::DeliveryFailed)));
        }
    }
}

#[tokio::test]
async fn own_sweep_does_not_act_on_a_card_settled_while_it_waited_for_the_lock() {
    let script = ScriptedCingulate::new();
    script.offer_own_cards(true);
    script
        .then(wire::CONSENT_ANSWERS, empty_page())
        .then(wire::CONSENT_ACK, Reply::Result(json!({})));
    let raised = card(CardKind::AppControl);
    let (planes, _dir, _) = planes(std::slice::from_ref(&raised), Arc::new(script.clone()));
    planes
        .consent_drain
        .register(CardKind::AppControl, Effects::new(false));
    let desk = &planes.consent;
    let lock = desk.settlement_lock(&raised.session);
    let guard = lock.lock().await;
    let pass = planes.consent_drain.run_own(desk, None, None, None);
    tokio::pin!(pass);
    tokio::select! {
        biased;
        _ = &mut pass => panic!("the pass must wait for the session lock"),
        () = std::future::ready(()) => {}
    }
    assert_eq!(script.opens(), 1);
    assert!(script.methods().is_empty());
    desk.mark_applied("el_1").unwrap();
    drop(guard);
    assert_eq!(pass.await.unwrap().unwrap().acked, Some(7));
    assert_eq!(script.methods(), [wire::CONSENT_ANSWERS, wire::CONSENT_ACK]);
    assert_eq!(desk.settled_in_calls(), ["el_1"]);
}

#[tokio::test(start_paused = true)]
async fn first_live_pass_waits_for_removals_or_uses_the_installed_gate_at_the_limit() {
    for finish_early in [true, false] {
        let script = ScriptedCingulate::new();
        script.offer_own_cards(true);
        script.then(
            wire::CONSENT_ANSWERS,
            Reply::Result(json!({"records":[record("answered")],"cursor":7})),
        );
        if finish_early {
            script.then(wire::CONSENT_ACK, Reply::Result(json!({})));
        }
        let (planes, _dir, _) = planes(&[card(CardKind::AppControl)], Arc::new(script.clone()));
        let effects = Effects::new(true);
        planes
            .consent_drain
            .register(CardKind::AppControl, effects.clone());
        let removals = &planes.management.agent_grants().revoke_drain;
        removals.begin();
        let desk = &planes.consent;
        assert!(desk.peer_features().await.unwrap().own_cards);
        let (_guard, live) = live(&planes).await;
        let pass = planes.consent_drain.run(desk, &live);
        tokio::pin!(pass);
        tokio::select! {
            biased;
            _ = &mut pass => panic!("a live call must wait on unread removals"),
            () = std::future::ready(()) => {}
        }
        assert_eq!(script.opens(), 0);
        tokio::time::advance(Duration::from_millis(1999)).await;
        tokio::select! {
            biased;
            _ = &mut pass => panic!("the two-second wait has not expired"),
            () = std::future::ready(()) => {}
        }
        assert_eq!(script.opens(), 0);
        if finish_early {
            crate::grant_revokes::tests::read_empty_queue(planes.management.agent_grants()).await;
        } else {
            tokio::time::advance(Duration::from_millis(1)).await;
        }
        let report = pass.await.unwrap();
        assert_eq!(script.opens(), 1);
        if finish_early {
            assert_eq!(report.applied, ["el_1"]);
            assert_eq!(report.acked, Some(7));
            assert_eq!(effects.applied.load(Ordering::SeqCst), 1);
        } else {
            assert_eq!(report.failed, ["el_1"]);
            assert!(report.acked.is_none());
            assert!(!desk.raised("el_1").unwrap().applied);
            assert_eq!(effects.applied.load(Ordering::SeqCst), 0);
        }
    }
}
