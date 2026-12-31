use super::*;
use crate::ability_grants::{
    mail_limit::{
        replies::{Access, Inventory, InventoryPages, Page},
        FreshAnswer, FreshAnswers, Update, WatchLease, WatchStamp,
    },
    GrantCommit, GuardRefusal,
};
use cortexkit_test_support::ScratchDir;
use std::{future::Future, num::NonZeroU64, sync::atomic::AtomicUsize};
use tokio::{
    sync::{watch, Semaphore},
    time::Instant,
};

const BOX: &str = "imap://synthetic-account/Inbox";

fn inventory(position: u64, rows: Value) -> Arc<Inventory> {
    let Page::Complete(inventory) = InventoryPages::new(None).unwrap().push(json!({
        "sync_state": "current", "log_position": position.to_string(), "restrictions": rows,
    })) else {
        panic!("invalid synthetic inventory");
    };
    Arc::new(inventory)
}

fn access(position: u64, revision: u64, restricted: bool) -> Access {
    Access::from_reply(json!({
        "sync_state": "current", "log_position": position.to_string(), "residence": "here",
        "residence_revision": "0", "restriction_revision": revision.to_string(),
        "broad_access_restricted": restricted, "assignments": [],
    }))
    .unwrap()
}

fn spawn_filing(task: BoxFuture<'static, ()>) {
    drop(tokio::spawn(task));
}

struct MailChoices(AtomicUsize);

impl FreshChoices for MailChoices {
    fn list(&self, token: Token) -> BoxFuture<'_, Result<Vec<ScopeChoice>, PickError>> {
        let id = match token {
            Token::Mail => {
                self.0.fetch_add(1, Ordering::SeqCst);
                BOX
            }
            Token::Calendar => "synthetic-calendar",
            _ => panic!("unexpected choice list"),
        };
        Box::pin(ready(Ok(vec![choice(id)])))
    }
}

struct RegistryAnswers {
    watch: watch::Receiver<WatchStamp>,
    inventory: Mutex<Arc<Inventory>>,
    reads: AtomicUsize,
    fail: AtomicBool,
    entered: Notify,
    resume: Semaphore,
}

impl FreshAnswers for Arc<RegistryAnswers> {
    fn answer<'a>(
        &'a self,
        store: &'a AbilityGrants,
        owner: &'a str,
        cutoff: Instant,
    ) -> FreshAnswer<'a> {
        Box::pin(async move {
            let began = (self.reads.fetch_add(1, Ordering::SeqCst) * 2 + 1) as u64;
            let refused = || store.mail_refusal(owner);
            if self.fail.load(Ordering::SeqCst) {
                self.entered.notify_one();
                let _ = self.resume.acquire().await;
                if self.fail.load(Ordering::SeqCst) {
                    return Err(refused());
                }
            }
            let stamp = *self.watch.borrow();
            let inventory = self.inventory.lock().unwrap().clone();
            let access = store
                .publish_mail_access(
                    owner,
                    stamp,
                    {
                        let row = inventory.row(owner);
                        access(
                            inventory.position(),
                            row.map_or(0, |row| row.restriction_revision.get()),
                            row.is_some_and(|row| row.restricted),
                        )
                    },
                    began,
                    began + 1,
                )
                .ok_or_else(refused)?;
            let (proof, _) = store.mail_file_proof(owner).map_err(|_| refused())?;
            store
                .verify_mail_pair(owner, (stamp, &inventory, &access), proof, cutoff)?
                .ok_or_else(refused)
        })
    }
}

struct Test {
    home: ScratchDir,
    store: Arc<AbilityGrants>,
    service: Arc<ScriptedCingulate>,
    desk: Arc<ConsentDesk>,
    live: Arc<LiveCall>,
    package: Package,
    choices: MailChoices,
    registry: Arc<RegistryAnswers>,
    watch: WatchLease,
    cards: Arc<Registry>,
    drain: Arc<ConsentDrain>,
}

impl Test {
    fn new() -> Self {
        let home = ScratchDir::new("mail-offers");
        let store = Arc::new(AbilityGrants::at_data_home_on(
            home.path(),
            Some("synthetic-machine".into()),
            Platform::MacOs,
        ));
        let watch = WatchLease::default();
        watch.update(Update::Opened);
        let observed = watch.subscribe();
        let stamp = *observed.borrow();
        let registry = Arc::new(RegistryAnswers {
            watch: observed.clone(),
            inventory: Mutex::new(inventory(0, json!([]))),
            reads: AtomicUsize::new(0),
            fail: AtomicBool::new(false),
            entered: Notify::new(),
            resume: Semaphore::new(0),
        });
        assert!(store
            .install_mail_reader(
                registry.clone(),
                &watch,
                Some("0123456789abcdef0123456789abcdef"),
                Arc::new(Notify::new()),
                Arc::new(Notify::new())
            )
            .unwrap());
        assert!(
            store.publish_mail_inventory(stamp, Some(registry.inventory.lock().unwrap().clone()))
        );
        let service = cingulate();
        let cards = Arc::new(Registry::default());
        let desk = Arc::new(ConsentDesk::with_store(
            Arc::new(service.clone()),
            cards.clone(),
        ));
        Self {
            home,
            store,
            service,
            desk,
            live: Arc::new(live("mail-offer")),
            package: parse_builtin(builtin_manifest(Token::Mail)).unwrap(),
            choices: MailChoices(AtomicUsize::new(0)),
            registry,
            watch,
            cards,
            drain: Arc::new(ConsentDrain::default()),
        }
    }

    fn version(&self) -> AbilityVersion {
        AbilityVersion::from_package(&self.package)
    }

    fn row(&self) -> Option<GrantRow> {
        self.store
            .snapshot(AGENT, &self.version().ability)
            .unwrap()
            .row
    }

    async fn file(&self, offered: OfferedPicks) -> Result<FiledTurnOn, FilingError> {
        let mail = self
            .store
            .admit_mail(AGENT, Instant::now() + HANG_GUARD)
            .await
            .unwrap();
        self.store
            .file_mail_turn_on(
                (&self.desk, &self.drain, &self.live),
                &self.package,
                offered,
                None,
                None,
                (mail, spawn_filing),
            )
            .await
    }

    fn marker(&self) {
        self.watch.update(Update::MarkerChanged);
        let stamp = *self.watch.subscribe().borrow();
        assert!(self
            .store
            .publish_mail_inventory(stamp, Some(self.registry.inventory.lock().unwrap().clone())));
    }

    async fn drain(
        &self,
        live: &LiveCall,
        ability: &str,
    ) -> crate::cingulate_client::desk::DrainReport {
        let version = self.version();
        let calendar = AbilityVersion::from_package(&package());
        let settle = TurnOnSettlement {
            grants: &self.store,
            resolve: OfferLookup::Fixture(&|name| {
                Lookup::Available(if name == calendar.ability {
                    calendar.clone()
                } else {
                    version.clone()
                })
            }),
            choices: &self.choices,
            publish: &|_| (),
            catalog: None,
        };
        bounded(settle.drain_for_mail_lookup(
            (&self.drain, &self.desk, live),
            None,
            &self.store,
            Some(ability),
            Instant::now() + HANG_GUARD,
        ))
        .await
        .unwrap()
    }
}

async fn bounded<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future)
        .await
        .expect("test operation must finish")
}

fn mail_allow(offered: &OfferedPicks) -> Value {
    let section = &offered.card_picks.sections[0];
    allow(offered, json!({section.key: [&section.options[0].id]}))
}

#[tokio::test]
async fn mail_c16_only_the_matching_call_checks_live_offers_and_ended_offers_need_no_check() {
    for ending in ["limited", "expired", "restart"] {
        let t = Test::new();
        let offered = offer(&t.package, &[BOX]).await;
        let answer = mail_allow(&offered);
        t.service.then(wire::CONSENT_REQUEST, raised(ASK));
        bounded(t.file(offered)).await.unwrap();
        let reads = t.registry.reads.load(Ordering::SeqCst);

        feed(&t.service, vec![answer.clone()]);
        assert_eq!(
            t.drain(&t.live, &AbilityVersion::from_package(&package()).ability)
                .await
                .acked,
            None
        );
        let other = live_for("mail-offer", "synthetic-other-owner");
        assert!(t
            .drain(&other, &t.version().ability)
            .await
            .applied
            .is_empty());
        assert_eq!(t.registry.reads.load(Ordering::SeqCst), reads);
        assert!(!t.desk.raised(ASK).unwrap().applied);

        match ending {
            "limited" => t.store.observe_mail_limit(AGENT, NonZeroU64::MIN).unwrap(),
            "expired" => {
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(31 * 60)).await;
            }
            _ => {
                let fresh = AbilityGrants::at_data_home_on(
                    t.home.path(),
                    Some("synthetic-machine".into()),
                    Platform::MacOs,
                );
                let reloaded =
                    ConsentDesk::with_store(Arc::new(t.service.clone()), t.cards.clone());
                feed(&t.service, vec![answer]);
                t.service.then(wire::CONSENT_ACK, Reply::Result(json!({})));
                let settle = TurnOnSettlement {
                    grants: &fresh,
                    resolve: OfferLookup::Fixture(&|_| {
                        panic!("a lost offer cannot resolve a package")
                    }),
                    choices: &t.choices,
                    publish: &|_| panic!("a lost offer cannot save"),
                    catalog: None,
                };
                let report = bounded(settle.drain_before_lookup(
                    &ConsentDrain::default(),
                    &reloaded,
                    &t.live,
                    None,
                ))
                .await
                .unwrap();
                assert_eq!(report.acked, Some(1));
                assert!(fresh
                    .snapshot(AGENT, &t.version().ability)
                    .unwrap()
                    .row
                    .is_none());
                continue;
            }
        }
        feed(&t.service, vec![answer]);
        t.service.then(wire::CONSENT_ACK, Reply::Result(json!({})));
        assert_eq!(
            t.drain(&t.live, &AbilityVersion::from_package(&package()).ability)
                .await
                .acked,
            Some(1)
        );
        assert_eq!(t.registry.reads.load(Ordering::SeqCst), reads);
        assert_eq!(t.choices.0.load(Ordering::SeqCst), 0);
        assert!(t.row().is_none());
    }
}

#[tokio::test]
async fn mail_c19_an_early_allow_is_skipped_during_refresh_and_uses_only_a_promoted_offer() {
    for renew in [false, true] {
        let t = Test::new();
        let offered = offer(&t.package, &[BOX]).await;
        let answer = mail_allow(&offered);
        let (called, started) = oneshot::channel();
        let (reply, response) = oneshot::channel();
        t.service.then(
            wire::CONSENT_REQUEST,
            Reply::Controlled {
                called,
                reply: response,
            },
        );
        let file = t.file(offered);
        tokio::pin!(file);
        tokio::select! {
            _ = &mut file => panic!("filing needs an id"),
            called = bounded(started) => called.unwrap(),
        }
        t.registry.fail.store(true, Ordering::SeqCst);
        t.marker();
        reply.send(json!({"elicitation_id":ASK})).unwrap();
        bounded(t.registry.entered.notified()).await;

        // The returned id and the Allow are both already visible. The same
        // session can process its answers while the original filing's read waits.
        feed(&t.service, vec![answer.clone()]);
        let skipped = t.drain(&t.live, &t.version().ability).await;
        assert!(skipped.applied.is_empty());
        assert_eq!(skipped.acked, None);
        assert!(!t.desk.raised(ASK).unwrap().applied);
        assert_eq!(t.choices.0.load(Ordering::SeqCst), 0);
        assert!(t.row().is_none());

        if renew {
            t.registry.fail.store(false, Ordering::SeqCst);
        } else {
            t.service
                .then(wire::CONSENT_WITHDRAW, Reply::Result(answer.clone()));
        }
        t.registry.resume.add_permits(1);
        if renew {
            assert_eq!(bounded(&mut file).await.unwrap().ask_id(), ASK);
        } else {
            assert!(matches!(
                bounded(&mut file).await,
                Err(FilingError::Mail(GuardRefusal::MailLimitUnknown { .. }))
            ));
            assert!(t.service.methods().contains(&wire::CONSENT_WITHDRAW.into()));
            t.registry.fail.store(false, Ordering::SeqCst);
            t.marker();
        }
        feed(&t.service, vec![answer.clone()]);
        if renew {
            t.service.then(wire::CONSENT_GET, Reply::Result(answer));
        }
        t.service.then(wire::CONSENT_ACK, Reply::Result(json!({})));
        assert_eq!(t.drain(&t.live, &t.version().ability).await.acked, Some(1));
        assert_eq!(t.row().is_some(), renew);
        assert_eq!(t.choices.0.load(Ordering::SeqCst), usize::from(renew));
        assert_eq!(
            t.service
                .methods()
                .iter()
                .filter(|method| *method == wire::CONSENT_REQUEST)
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn mail_c19_a_cancelled_filing_still_withdraws_its_returned_id() {
    let t = Test::new();
    let offered = offer(&t.package, &[BOX]).await;
    let answer = mail_allow(&offered);
    let (called, started) = oneshot::channel();
    let (reply, response) = oneshot::channel();
    let (withdrawing, withdrawn) = oneshot::channel();
    let (withdraw_reply, withdraw_response) = oneshot::channel();
    t.service
        .then(
            wire::CONSENT_REQUEST,
            Reply::Controlled {
                called,
                reply: response,
            },
        )
        .then(
            wire::CONSENT_WITHDRAW,
            Reply::Controlled {
                called: withdrawing,
                reply: withdraw_response,
            },
        );
    {
        let file = t.file(offered);
        tokio::pin!(file);
        tokio::select! {
            _ = &mut file => panic!("filing needs an id"),
            called = bounded(started) => called.unwrap(),
        }
    }
    reply.send(json!({"elicitation_id":ASK})).unwrap();
    bounded(withdrawn).await.unwrap();
    withdraw_reply.send(answer.clone()).unwrap();
    feed(&t.service, vec![answer]);
    t.service.then(wire::CONSENT_ACK, Reply::Result(json!({})));
    assert_eq!(t.drain(&t.live, &t.version().ability).await.acked, Some(1));
    assert!(t.row().is_none());
    assert_eq!(t.choices.0.load(Ordering::SeqCst), 0);
    assert!(!t.service.methods().contains(&wire::CONSENT_DETACH.into()));
}

#[tokio::test]
async fn a_retired_mail_filing_with_a_lost_withdrawal_is_taken_back_by_the_next_sweep() {
    for reply in [
        Reply::Transport,
        Reply::Result(json!({"elicitation_id":"other-card","state":"withdrawn"})),
        Reply::Result(json!({"elicitation_id":"other-card","state":"answered"})),
    ] {
        retry_retired_mail_withdrawal(reply).await;
    }
}

async fn retry_retired_mail_withdrawal(first_withdrawal: Reply) {
    let t = Test::new();
    let offered = offer(&t.package, &[BOX]).await;
    let answer = mail_allow(&offered);
    let (called, started) = oneshot::channel();
    let (give_id, reply) = oneshot::channel();
    t.service
        .then(wire::CONSENT_REQUEST, Reply::Controlled { called, reply })
        .then(wire::CONSENT_WITHDRAW, first_withdrawal);
    {
        let file = t.file(offered);
        tokio::pin!(file);
        tokio::select! {
            _ = &mut file => panic!("filing needs an id"),
            called = bounded(started) => called.unwrap(),
        }
    }
    give_id.send(json!({"elicitation_id":ASK})).unwrap();
    bounded(async {
        while !t.service.methods().contains(&wire::CONSENT_WITHDRAW.into()) {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(t.desk.raised(ASK).is_some());

    t.service.then(
        wire::CONSENT_WITHDRAW,
        Reply::Result(json!({"elicitation_id":ASK,"state":"withdrawn"})),
    );
    feed(&t.service, vec![answer]);
    t.service.then(wire::CONSENT_ACK, Reply::Result(json!({})));
    assert_eq!(t.drain(&t.live, &t.version().ability).await.acked, Some(1));
    assert!(t.desk.raised(ASK).is_none());
    assert!(t.row().is_none());
    assert_eq!(t.choices.0.load(Ordering::SeqCst), 0);
    assert_eq!(
        t.service
            .methods()
            .iter()
            .filter(|method| *method == wire::CONSENT_WITHDRAW)
            .count(),
        2
    );
}

#[tokio::test]
async fn a_retired_mail_filing_restarts_as_an_ack_only_even_if_its_answer_has_expired() {
    use crate::cingulate_client::desk::FileRegistryStore;

    for in_feed in [true, false] {
        let mut t = Test::new();
        let path = t.home.path().join("raised.json");
        let reopen = |service: &Arc<ScriptedCingulate>| {
            Arc::new(ConsentDesk::with_store(
                Arc::new(service.clone()),
                Arc::new(FileRegistryStore::new(path.clone())),
            ))
        };
        t.desk = reopen(&t.service);
        let offered = offer(&t.package, &[BOX]).await;
        let answer = mail_allow(&offered);
        let (called, started) = oneshot::channel();
        let (give_id, reply) = oneshot::channel();
        t.service
            .then(wire::CONSENT_REQUEST, Reply::Controlled { called, reply })
            .then(wire::CONSENT_WITHDRAW, Reply::Result(answer.clone()));
        {
            let file = t.file(offered);
            tokio::pin!(file);
            tokio::select! {
                _ = &mut file => panic!("filing needs an id"),
                called = bounded(started) => called.unwrap(),
            }
        }
        give_id.send(json!({"elicitation_id":ASK})).unwrap();
        bounded(async {
            while !t
                .desk
                .raised(ASK)
                .is_some_and(|card| card.applied && card.lifecycle.ack_owed)
            {
                tokio::task::yield_now().await;
            }
            let lock = t.desk.settlement_lock(t.live.session());
            let _settled = lock.lock().await;
        })
        .await;

        t.desk = reopen(&t.service);
        t.store = Arc::new(AbilityGrants::at_data_home_on(
            t.home.path(),
            Some("synthetic-machine".into()),
            Platform::MacOs,
        ));
        assert!(t.desk.owes_ack(&t.live));
        assert!(t.desk.unapplied_for(&t.live).is_empty());
        feed(&t.service, in_feed.then_some(answer).into_iter().collect());
        t.service.then(wire::CONSENT_ACK, Reply::Result(json!({})));
        assert_eq!(t.drain(&t.live, &t.version().ability).await.acked, Some(1));
        assert!(t.row().is_none());
        assert_eq!(t.choices.0.load(Ordering::SeqCst), 0);
        assert!(reopen(&t.service).raised(ASK).is_none());
        assert_eq!(
            t.service
                .methods()
                .iter()
                .filter(|method| *method == wire::CONSENT_WITHDRAW)
                .count(),
            1
        );
        assert_eq!(
            t.service
                .methods()
                .iter()
                .filter(|method| *method == wire::CONSENT_ACK)
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn mail_c19_the_filing_reservation_alone_drains_until_the_request_returns() {
    for reserved in [false, true] {
        let t = Test::new();
        t.store.mail_call_records_opened(true).unwrap();
        let offered = offer(&t.package, &[BOX]).await;
        let (called, started) = oneshot::channel();
        let (id, response) = oneshot::channel();
        let (withdrawing, withdrawn) = oneshot::channel();
        let (withdraw_reply, withdraw_response) = oneshot::channel();
        let mail = t
            .store
            .admit_mail(AGENT, Instant::now() + HANG_GUARD)
            .await
            .unwrap();
        if reserved {
            t.service.then(
                wire::CONSENT_REQUEST,
                Reply::Controlled {
                    called,
                    reply: response,
                },
            );
            t.service.then(
                wire::CONSENT_WITHDRAW,
                Reply::Controlled {
                    called: withdrawing,
                    reply: withdraw_response,
                },
            );
        } else {
            t.store.observe_mail_limit(AGENT, NonZeroU64::MIN).unwrap();
        }
        let file = t.store.file_mail_turn_on(
            (&t.desk, &t.drain, &t.live),
            &t.package,
            offered,
            None,
            None,
            (mail, spawn_filing),
        );
        tokio::pin!(file);
        if reserved {
            tokio::select! {
                _ = &mut file => panic!("the reserved request has not returned"),
                called = bounded(started) => called.unwrap(),
            }
            t.store.observe_mail_limit(AGENT, NonZeroU64::MIN).unwrap();
            assert!(!t.store.mail_limit_drained_for_test(AGENT, NonZeroU64::MIN));
            id.send(json!({"elicitation_id":ASK})).unwrap();
        }
        assert!(matches!(
            bounded(&mut file).await,
            Err(FilingError::Mail(GuardRefusal::MailLimited))
        ));
        if reserved {
            bounded(withdrawn).await.unwrap();
            assert!(t.store.mail_limit_drained_for_test(AGENT, NonZeroU64::MIN));
            withdraw_reply
                .send(json!({"elicitation_id":ASK,"state":"withdrawn"}))
                .unwrap();
        } else {
            assert!(!t.service.methods().contains(&wire::CONSENT_REQUEST.into()));
        }
        assert!(t.row().is_none());
    }
}

#[tokio::test]
async fn mail_retirement_wakes_the_own_sweep_after_the_call_has_gone() {
    let t = Test::new();
    t.service.offer_own_cards(true);
    t.store.mail_call_records_opened(true).unwrap();
    let offered = offer(&t.package, &[BOX]).await;
    let answer = mail_allow(&offered);
    t.service.then(wire::CONSENT_REQUEST, raised(ASK));
    bounded(t.file(offered)).await.unwrap();

    feed(&t.service, vec![answer.clone()]);
    let skipped = bounded(t.drain.sweep_cards_for_test(&t.desk)).await;
    assert_eq!(skipped.acked, None);
    assert!(!t.service.methods().contains(&wire::CONSENT_WITHDRAW.into()));

    t.store.observe_mail_limit(AGENT, NonZeroU64::MIN).unwrap();
    assert!(t.store.mail_limit_drained_for_test(AGENT, NonZeroU64::MIN));
    bounded(t.drain.card_look_for_test()).await;
    assert!(t.desk.is_lost_to_a_call(&t.desk.raised(ASK).unwrap()));

    t.service
        .then(wire::CONSENT_WITHDRAW, Reply::Result(answer.clone()));
    feed(&t.service, vec![answer]);
    t.service.then(wire::CONSENT_ACK, Reply::Result(json!({})));
    let swept = bounded(t.drain.sweep_cards_for_test(&t.desk)).await;
    assert_eq!(swept.acked, Some(1));
    assert!(t.row().is_none());
    assert_eq!(t.choices.0.load(Ordering::SeqCst), 0);
    assert_eq!(
        t.service
            .methods()
            .iter()
            .filter(|method| *method == wire::CONSENT_WITHDRAW)
            .count(),
        1
    );
}

#[tokio::test]
async fn mail_o2_an_open_card_uses_its_id_after_a_shared_marker() {
    let t = Test::new();
    let offered = offer(&t.package, &[BOX]).await;
    let answer = mail_allow(&offered);
    let mail = t
        .store
        .admit_mail(AGENT, Instant::now() + HANG_GUARD)
        .await
        .unwrap();
    t.service.then(wire::CONSENT_REQUEST, raised(ASK));
    let filed = bounded(t.store.file_mail_turn_on(
        (&t.desk, &t.drain, &t.live),
        &t.package,
        offered,
        None,
        None,
        (mail.clone(), spawn_filing),
    ))
    .await
    .unwrap();
    let (awaiting, waiting) = oneshot::channel();
    let (allowed, allow_result) = oneshot::channel();
    t.service.then(
        wire::CONSENT_AWAIT,
        Reply::Controlled {
            called: awaiting,
            reply: allow_result,
        },
    );
    let mut session = t.desk.session(&t.live).await.unwrap();
    let version = t.version();
    let settle = TurnOnSettlement {
        grants: &t.store,
        resolve: OfferLookup::Fixture(&|_| Lookup::Available(version.clone())),
        choices: &t.choices,
        publish: &|_| (),
        catalog: None,
    };
    let call = settle.await_mail_filed(&mut session, &filed, PARK, pending(), &t.store, &mail);
    tokio::pin!(call);
    tokio::select! {
        _ = &mut call => panic!("the call must wait on its card"),
        result = bounded(waiting) => result.unwrap(),
    }
    t.marker();
    allowed.send(answer).unwrap();
    assert!(matches!(
        bounded(&mut call).await,
        CallAnswer::Covered { .. }
    ));
    assert_eq!(
        t.service
            .methods()
            .iter()
            .filter(|method| *method == wire::CONSENT_REQUEST)
            .count(),
        1
    );
    assert!(t.row().is_some());
}

#[tokio::test]
async fn mail_l3_a_false_revision_retires_a_settings_save_and_offer_without_observing_the_limit() {
    let t = Test::new();
    t.store.mail_call_records_opened(true).unwrap();
    let offered = offer(&t.package, &[BOX]).await;
    let answer = mail_allow(&offered);
    t.service.then(wire::CONSENT_REQUEST, raised(ASK));
    bounded(t.file(offered)).await.unwrap();

    let before = t
        .store
        .settings_mail_proof(AGENT, Instant::now() + HANG_GUARD)
        .await
        .unwrap();
    let version = t.version();
    let row = GrantRow {
        agent_id: AGENT.into(),
        ability: version.ability.clone(),
        reach: version.reach,
        reach_digest: version.reach_digest,
        acts_allowed: version.acts,
        picks: Picks {
            stores: [(Token::Mail.as_str().into(), vec![BOX.into()])].into(),
            apps: vec![],
            sites: vec![],
            mail_address: None,
        },
        granted_at_ms: 1,
        machine_uuid: None,
    };
    let grant_stamp = t.store.snapshot(AGENT, &version.ability).unwrap().stamp;

    let stamp = *t.watch.subscribe().borrow();
    let inventory = inventory(
        2,
        json!([{
            "agent_id": AGENT, "restriction_revision": "2", "broad_access_restricted": false,
        }]),
    );
    assert!(t
        .store
        .publish_mail_inventory(stamp, Some(inventory.clone())));
    let current = t
        .store
        .publish_mail_access(AGENT, stamp, access(2, 2, false), 10, 11)
        .unwrap();
    let evidence = (stamp, &inventory, &current);
    assert!(t
        .store
        .prepare_mail_lift(AGENT, evidence, Instant::now() + HANG_GUARD));
    t.store.write_mail_registry_state().unwrap();
    assert!(t.store.mail_confirmation_ready(AGENT, evidence));
    assert!(matches!(
        t.store
            .commit_settings_grant_checked(row.clone(), grant_stamp, Some(&before), || true)
            .unwrap(),
        Err(GuardRefusal::MailLimitUnknown { .. })
    ));
    *t.registry.inventory.lock().unwrap() = inventory;

    let reads = t.registry.reads.load(Ordering::SeqCst);
    feed(&t.service, vec![answer]);
    t.service.then(wire::CONSENT_ACK, Reply::Result(json!({})));
    assert_eq!(t.drain(&t.live, &t.version().ability).await.acked, Some(1));
    assert_eq!(t.registry.reads.load(Ordering::SeqCst), reads);
    assert_eq!(t.choices.0.load(Ordering::SeqCst), 0);
    assert!(t.row().is_none());
    let after = t
        .store
        .settings_mail_proof(AGENT, Instant::now() + HANG_GUARD)
        .await
        .unwrap();
    assert!(matches!(
        t.store
            .commit_settings_grant_checked(row, grant_stamp, Some(&after), || true)
            .unwrap(),
        Ok(GrantCommit::Saved(_))
    ));
}

#[tokio::test]
async fn mail_c16_a_waiting_registry_does_not_hold_either_answer_walk_lock() {
    for own_cards in [false, true] {
        let t = Test::new();
        t.service.offer_own_cards(own_cards);
        let offered = offer(&t.package, &[BOX]).await;
        let mail_answer = mail_allow(&offered);
        t.service.then(wire::CONSENT_REQUEST, raised(ASK));
        bounded(t.file(offered)).await.unwrap();

        let calendar = package();
        let calendar_name = AbilityVersion::from_package(&calendar).ability;
        let choices = offer(&calendar, &["synthetic-calendar"]).await;
        let mut calendar_answer = allow(&choices, first(&choices));
        calendar_answer["elicitation_id"] = json!("el_calendar");
        let mut session = t.desk.session(&t.live).await.unwrap();
        t.service.then(wire::CONSENT_REQUEST, raised("el_calendar"));
        file(&t.store, &mut session, &calendar, choices).await;

        t.registry.fail.store(true, Ordering::SeqCst);
        let version = t.version();
        let waiting = t.drain(&t.live, &version.ability);
        tokio::pin!(waiting);
        tokio::select! {
            _ = &mut waiting => panic!("the matching call needs registry evidence"),
            () = bounded(t.registry.entered.notified()) => {},
        }
        let reads = t.registry.reads.load(Ordering::SeqCst);
        t.service.then(
            wire::CONSENT_ANSWERS,
            Reply::Result(json!({
                "records": [mail_answer.clone()], "continuation": 1, "cursor": 1,
            })),
        );
        t.service.then(
            wire::CONSENT_ANSWERS,
            Reply::Result(json!({
                "records": [calendar_answer.clone()], "cursor": 2,
            })),
        );
        t.service
            .then(wire::CONSENT_GET, Reply::Result(calendar_answer));
        let skipped = t.drain(&t.live, &calendar_name).await;
        assert_eq!(skipped.applied, ["el_calendar"]);
        assert!(t
            .store
            .snapshot(AGENT, &calendar_name)
            .unwrap()
            .row
            .is_some());
        assert_eq!(skipped.acked, None);
        assert_eq!(t.registry.reads.load(Ordering::SeqCst), reads);

        feed(&t.service, vec![mail_answer.clone()]);
        t.service
            .then(wire::CONSENT_GET, Reply::Result(mail_answer));
        t.service.then(wire::CONSENT_ACK, Reply::Result(json!({})));
        t.registry.fail.store(false, Ordering::SeqCst);
        t.registry.resume.add_permits(1);
        assert_eq!(bounded(&mut waiting).await.acked, Some(1));
        assert!(t.row().is_some());
        assert_eq!(t.choices.0.load(Ordering::SeqCst), 1);
    }
}
