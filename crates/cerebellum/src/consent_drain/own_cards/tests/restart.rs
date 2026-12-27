//! A card's answer counts after a restart of the module, after the end of the chat
//! that asked, and never for more than the card offered.

use super::*;
use crate::agent_grants::GrantHolder;
use crate::browser_consent::{self, WebsiteTiming};
use crate::cingulate_client::live_call::SessionKey;
use crate::computer_grants::{AppCode, AppIdentity, AppIdentityUnreadable};
use cerebellum_computer::platform::{ProcessGrant, TargetResolution};

const SITE: &str = "https://shop.example.com";
const WEBSITE_ALWAYS: &str = "allow_origin_always";

/// Ask for a website in the Fonso's own browser, and return the card's id. The call
/// doesn't wait for the answer.
async fn ask_website(planes: &Planes) -> String {
    let facts = planes.routes.get(1, 1).unwrap();
    app::with_live(async {
        let live = crate::consent_drain::live_call_on(&facts, planes, (1, 1)).unwrap();
        let mut session = planes.consent.session(&live).await.unwrap();
        let management = &planes.management;
        let (_, question) = management
            .websites
            .open_browser_grant_at_tier(
                &facts.identity.conversation_key,
                vec![SITE.into()],
                vec![],
                None,
                true,
                Some(FONSO),
            )
            .await
            .unwrap();
        let mut question = question.expect("a card about the website");
        let timing = WebsiteTiming::InAdvance;
        management
            .websites
            .freeze_browser_offer(&mut question, &session, timing, planes.approval_settings())
            .unwrap();
        let raised = browser_consent::raise(
            management,
            &planes.consent,
            &live,
            &mut session,
            timing,
            &question,
            true,
            false,
        );
        raised.await.unwrap().0
    })
    .await
}

fn site() -> GrantSubject {
    GrantSubject::Domain("example.com".into())
}

fn saved_cards(computer: &Computer) -> Value {
    let path = computer.registry().path().to_owned();
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn save_cards(computer: &Computer, cards: &Value) {
    let path = computer.registry().path().to_owned();
    std::fs::write(path, serde_json::to_vec(cards).unwrap()).unwrap();
}

/// Everything about how a chat ends that this module does.
async fn end_chat(planes: &Planes, session: &SessionKey) {
    crate::consent_drain::forget_session(planes, session);
    let conversation = planes.routes.get(1, 1).unwrap().identity.conversation_key;
    crate::revoke_scope(planes, &BTreeSet::from([conversation])).await;
}

#[tokio::test(start_paused = true)]
async fn an_answer_after_a_restart_is_saved_like_any_other() {
    for (website, option, lasting) in [
        (false, "allow_always", true),
        (false, "allow_30m", false),
        (true, WEBSITE_ALWAYS, true),
        (true, "allow_30m", false),
    ] {
        let computer = Computer::new(true);
        let planes = computer.start();
        if website {
            ask_website(&planes).await;
        } else {
            ask_and_leave(&planes).await;
        }
        drop(planes);
        let planes = computer.start();
        computer.answer("el_1", option);
        let answered = computer.wall.now_ms();
        computer.pass(10 * MINUTE);
        read_all(&planes).await;

        let grants = planes.management.agent_grants();
        let [row] = &grants.live_rows(None, grants.now_ms()).unwrap()[..] else {
            panic!(
                "{option} for {} is saved",
                if website { SITE } else { EDITOR }
            );
        };
        let expected = match (website, lasting) {
            (false, _) => editor(),
            (true, true) => site(),
            (true, false) => GrantSubject::Origin(SITE.into()),
        };
        assert_eq!(row.subject, expected);
        assert_eq!(row.card_ref.as_deref(), Some("el_1"));
        let ends = (!lasting).then_some(answered + 30 * MINUTE);
        assert_eq!(
            row.expires_at_ms, ends,
            "{option}: the time counts from the answer"
        );
        assert!(computer.approvals.unacknowledged().is_empty());
        assert_eq!(
            computer.approvals.record("el_1")["execution_reason"],
            "nobody_waits"
        );
        computer.pass(20 * MINUTE);
        assert_eq!(allowed(&planes).len(), usize::from(lasting));
    }
}

#[tokio::test(start_paused = true)]
async fn thirty_minutes_that_cant_be_measured_allow_nothing() {
    for website in [true, false] {
        for passed in [false, true] {
            let computer = Computer::new(true);
            let planes = computer.start();
            if website {
                ask_website(&planes).await;
            } else {
                ask_and_leave(&planes).await;
            }
            computer.answer("el_1", "allow_30m");
            drop(planes);
            if passed {
                computer.pass(31 * MINUTE);
            } else {
                // The computer was started again: ten minutes by the wall clock, and an
                // elapsed clock that has already passed the old reading.
                computer.wall.advance_ms(10 * MINUTE);
                computer.uptime.set_ms(700 * MINUTE);
            }
            let planes = computer.start();
            read_all(&planes).await;
            assert_eq!(allowed(&planes), [], "website: {website}, passed: {passed}");
            assert!(computer.approvals.unacknowledged().is_empty());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn an_open_card_is_joined_after_a_restart() {
    let computer = Computer::new(true);
    let planes = computer.start();
    ask_and_leave(&planes).await;
    assert_eq!(ask_website(&planes).await, "el_2");
    drop(planes);
    let planes = computer.start();
    let _reader = reader(&planes);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(computer.approvals.open(), ["el_1", "el_2"]);

    ask_and_leave(&planes).await;
    assert_eq!(ask_website(&planes).await, "el_2");
    assert_eq!(computer.approvals.open(), ["el_1", "el_2"]);

    // A call that waits on the old card gets its answer.
    let mut reply = ask(&planes).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    computer.answer("el_1", "allow_always");
    let reply = app::wire_reply(&mut reply).await;
    assert_eq!(reply["outcome"], "granted", "{reply}");
    computer.answer("el_2", WEBSITE_ALWAYS);
    planes.consent_drain.look();
    all_acknowledged(&computer.approvals).await;
    let mut allowed = allowed(&planes);
    allowed.sort_by_key(|subject| *subject != editor());
    assert_eq!(allowed, [editor(), site()]);
}

#[tokio::test(start_paused = true)]
async fn a_stop_leaves_the_card_open_for_the_next_run() {
    let computer = Computer::new(true);
    let planes = computer.start();
    let mut waiting = ask(&planes).await;
    computer
        .approvals
        .until("a waiting call", |approvals| {
            approvals
                .methods(Caller::Session)
                .contains(&wire::CONSENT_AWAIT.to_owned())
        })
        .await;
    planes.drain_signal.send_replace(true);
    app::wire_reply(&mut waiting).await;
    assert_eq!(computer.approvals.open(), ["el_1"]);
    drop(planes);
    let planes = computer.start();
    computer.answer("el_1", "allow_always");
    read_all(&planes).await;
    assert_eq!(allowed(&planes), [editor()]);
}

#[tokio::test(start_paused = true)]
async fn only_a_card_that_would_be_lost_holds_back_a_planned_restart() {
    let computer = Computer::new(true);
    let planes = computer.start();
    ask_and_leave(&planes).await;
    let now = crate::wall_clock_ms();
    let mut cards = saved_cards(&computer);
    cards["cards"][0]["lifecycle"]["raised_at_ms"] = json!(now);
    for (program_waits, own_cards, held_back) in [
        (false, true, false),
        (true, true, true),
        (false, false, true),
    ] {
        cards["cards"][0]["lifecycle"]["program_waits"] = json!(program_waits);
        save_cards(&computer, &cards);
        computer.approvals.offer_own_cards(own_cards);
        let planes = computer.start();
        planes.consent.peer_features().await;
        assert_eq!(planes.consent.any_waiting(), held_back);
    }
}

#[tokio::test(start_paused = true)]
async fn with_an_older_approvals_a_restart_asks_again_as_before() {
    let computer = Computer::new(false);
    let planes = computer.start();
    ask_and_leave(&planes).await;
    drop(planes);
    let planes = computer.start();
    app::drain_call(&planes, 1, 1).await;
    assert!(computer.approvals.open().is_empty());
    assert_eq!(computer.approvals.record("el_1")["state"], "withdrawn");
    ask_and_leave(&planes).await;
    assert_eq!(computer.approvals.open(), ["el_2"]);
    assert_eq!(computer.approvals.opened(Caller::Module), 0);
}

/// Change the saved write of the only card, and let the person say "always".
async fn allowed_after(website: bool, change: impl FnOnce(&mut Value)) -> usize {
    let computer = Computer::new(true);
    let planes = computer.start();
    let option = if website {
        ask_website(&planes).await;
        WEBSITE_ALWAYS
    } else {
        ask_and_leave(&planes).await;
        "allow_always"
    };
    drop(planes);
    let mut cards = saved_cards(&computer);
    let write = &mut cards["cards"][0]["lifecycle"]["saved_write"];
    assert!(write.is_object(), "{cards}");
    change(write);
    save_cards(&computer, &cards);
    computer.answer("el_1", option);
    let planes = computer.start();
    read_all(&planes).await;
    assert!(planes.consent.registry_health_message().is_none());
    assert!(computer.approvals.unacknowledged().is_empty());
    allowed(&planes).len()
}

#[tokio::test(start_paused = true)]
async fn a_saved_write_that_isnt_exactly_what_the_card_offered_allows_nothing() {
    let always = |write: &mut Value, change: &dyn Fn(&mut Value)| {
        let options = write["options"].as_array_mut().unwrap();
        let mut lasting = options
            .iter_mut()
            .filter(|option| option["option"].as_str().unwrap().ends_with("always"));
        change(lasting.next().unwrap());
    };
    for website in [false, true] {
        assert_eq!(allowed_after(website, |_| {}).await, 1);
        let damaged = allowed_after(website, |write| *write = json!("{"));
        assert_eq!(damaged.await, 0, "damaged");
        let newer = allowed_after(website, |write| write["format"] = json!(2));
        assert_eq!(newer.await, 0, "a newer format");
        let unknown = allowed_after(website, |write| write["people"] = json!(["Bea"]));
        assert_eq!(unknown.await, 0, "a member that only a newer version knows");
        let wider = allowed_after(website, |write| {
            let everything = if website {
                GrantSubject::AllSites
            } else {
                GrantSubject::WholeComputer
            };
            always(write, &|option| {
                option["subjects"] = serde_json::to_value([&everything]).unwrap();
            });
        });
        assert_eq!(wider.await, 0, "more than the option offered");
        let higher = allowed_after(website, |write| {
            always(write, &|option| option["level"] = json!(9));
        });
        assert_eq!(higher.await, 0, "more actions");
        let longer = allowed_after(website, |write| {
            for option in write["options"].as_array_mut().unwrap() {
                option["lasting"] = json!(true);
            }
        });
        assert_eq!(longer.await, 0, "longer");
        let another = allowed_after(website, |write| {
            write["holder"] = serde_json::to_value(GrantHolder::Head {
                agent_id: "another-fonso".into(),
            })
            .unwrap();
        });
        assert_eq!(another.await, 0, "for another Fonso");
        let elsewhere = allowed_after(website, |write| write["machine"] = json!("another"));
        assert_eq!(elsewhere.await, 0, "for another computer");
    }
}

#[tokio::test(start_paused = true)]
async fn what_the_person_allows_after_the_chat_belongs_to_the_fonso() {
    for restarted in [false, true] {
        let computer = Computer::new(true);
        let planes = computer.start();
        ask_and_leave(&planes).await;
        ask_website(&planes).await;
        end_chat(&planes, &app::session_key(FONSO)).await;
        read_all(&planes).await;
        assert_eq!(computer.approvals.open(), ["el_1", "el_2"]);
        let planes = if restarted {
            drop(planes);
            computer.start()
        } else {
            planes
        };
        computer.answer("el_1", "allow_always");
        computer.answer("el_2", "allow_30m");
        read_all(&planes).await;
        assert_eq!(allowed(&planes).len(), 2, "restarted: {restarted}");
        assert!(computer.approvals.unacknowledged().is_empty());
        assert_eq!(
            computer.approvals.record("el_1")["execution_reason"],
            "nobody_waits"
        );
    }
}

/// The next chat can have the same conversation. It can't wait on the old card.
#[tokio::test(start_paused = true)]
async fn a_later_chat_gets_a_card_of_its_own() {
    let computer = Computer::new(true);
    let planes = computer.start();
    ask_and_leave(&planes).await;
    end_chat(&planes, &app::session_key(FONSO)).await;
    read_all(&planes).await;
    let mut facts = planes.routes.get(1, 1).unwrap();
    facts.scope.as_mut().unwrap().scope_epoch += 1;
    planes.routes.insert(1, 1, facts);
    ask_and_leave(&planes).await;
    assert_eq!(computer.approvals.open(), ["el_1", "el_2"]);
}

#[tokio::test(start_paused = true)]
async fn once_has_nobody_left_after_the_chat() {
    let computer = Computer::new(true);
    let mut card = raised("el_1", CardKind::AppControl, FONSO);
    card.lifecycle.chat_over = true;
    computer.approvals.file(&card.session, "el_1", FONSO);
    computer.registry().save(&[card]).unwrap();
    let planes = computer.start();
    let saves = Arc::new(Saves::default());
    planes
        .consent_drain
        .register(CardKind::AppControl, saves.clone());
    computer.answer("el_1", "allow_once");
    read_all(&planes).await;
    assert!(saves.saved().is_empty());
    let record = computer.approvals.record("el_1");
    assert_eq!(record["execution"], "approved_not_executed");
    assert_eq!(record["execution_reason"], "session_ended");
    assert!(computer.approvals.unacknowledged().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_worker_s_card_ends_with_its_session() {
    let computer = Computer::new(true);
    let planes = computer.start();
    ask_and_leave(&planes).await;
    drop(planes);
    let session = app::session_key(FONSO);
    let mut cards = saved_cards(&computer);
    // A worker's card has no lasting choice.
    let timed = |options: &mut Value, name: &dyn Fn(&Value) -> bool| {
        options
            .as_array_mut()
            .unwrap()
            .retain(|option| name(option));
    };
    let card = &mut cards["cards"][0];
    timed(&mut card["grant_ids"], &|id| {
        !id.as_str().unwrap().ends_with("always")
    });
    let write = &mut card["lifecycle"]["saved_write"];
    timed(&mut write["options"], &|option| option["lasting"] == false);
    write["holder"] = serde_json::to_value(GrantHolder::Worker {
        agent_id: FONSO.into(),
        scope_ref: session.scope_ref.clone(),
    })
    .unwrap();
    save_cards(&computer, &cards);
    for ended in [false, true] {
        let planes = computer.start();
        planes.consent.peer_features().await;
        assert!(planes.consent.raised("el_1").unwrap().write().is_some());
        if ended {
            end_chat(&planes, &session).await;
            computer.answer("el_1", "allow_30m");
            read_all(&planes).await;
            assert_eq!(allowed(&planes), []);
            assert!(computer.approvals.unacknowledged().is_empty());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_fonso_that_moved_to_another_computer_gets_nothing_here() {
    for moved in [false, true] {
        let computer = Computer::new(true);
        let planes = computer.start();
        ask_and_leave(&planes).await;
        computer.answer("el_1", "allow_always");
        drop(planes);
        let home = ScratchDir::new("moved-fonso");
        let mut planes = app::app_planes();
        planes.agent_data = Arc::new(Participant::at(home.path()));
        if moved {
            let folder =
                cerebellum_core::format_floor::module_directory(home.path()).join("agent-data");
            std::fs::write(
                folder.join("released.json"),
                json!({"v": 1, "agents": {FONSO: {"cut": "cut-1", "to": "computer"}}}).to_string(),
            )
            .unwrap();
            planes.agent_data = Arc::new(Participant::at(home.path()));
        }
        planes.management = Arc::new(
            crate::management::ManagementPlane::new(Arc::new(app::Running))
                .with_agent_grants(computer.grants()),
        );
        let planes =
            planes.with_cingulate(Arc::new(computer.approvals.clone()), computer.registry());
        read_all(&planes).await;
        assert_eq!(allowed(&planes).len(), usize::from(!moved));
        assert!(computer.approvals.unacknowledged().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn the_cards_of_a_deleted_fonso_are_taken_back() {
    for answered in [false, true] {
        let computer = Computer::new(true);
        let planes = computer.start();
        ask_and_leave(&planes).await;
        ask_website(&planes).await;
        planes.consent.forget_agent(FONSO).unwrap();
        if answered {
            computer.answer("el_1", "allow_always");
        }
        drop(planes);
        let planes = computer.start();
        read_all(&planes).await;
        assert!(computer.approvals.open().is_empty());
        assert!(computer.approvals.unacknowledged().is_empty());
        assert_eq!(allowed(&planes), []);
    }
}

/// The program that runs now, under the same name as before.
struct Replaced;

struct OtherSigner;

impl AppCode for OtherSigner {
    fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
        Ok(AppIdentity {
            team_id: Some("OTHER00002".into()),
            designated_requirement: "certificate leaf[subject.OU] = \"OTHER00002\"".into(),
            ad_hoc: false,
            apple_anchored: false,
        })
    }

    fn satisfies(&self, requirement: &str) -> Result<bool, AppIdentityUnreadable> {
        Ok(requirement == self.identity()?.designated_requirement)
    }
}

impl crate::computer_capability::apps::TargetResolver for Replaced {
    fn resolve(&self, bundle: &str) -> TargetResolution {
        app::Running.resolve(bundle)
    }

    fn app_code(&self, _: &ProcessGrant) -> Arc<dyn AppCode> {
        Arc::new(OtherSigner)
    }
}

#[tokio::test(start_paused = true)]
async fn another_program_under_the_same_name_gets_nothing_from_the_answer() {
    let computer = Computer::new(true);
    let planes = computer.start();
    ask_and_leave(&planes).await;
    drop(planes);
    let mut planes = app::app_planes();
    planes.management = Arc::new(
        crate::management::ManagementPlane::new(Arc::new(Replaced))
            .with_agent_grants(computer.grants()),
    );
    let planes = planes.with_cingulate(Arc::new(computer.approvals.clone()), computer.registry());
    computer.answer("el_1", "allow_always");
    read_all(&planes).await;
    // The permission is for the program that the card was about.
    assert!(computer.saved_grants().contains("FIXTURE001"));
    ask_and_leave(&planes).await;
    assert_eq!(computer.approvals.open(), ["el_2"]);
}

/// The queue of removals can become unread between the reader's look and the write.
#[tokio::test(start_paused = true)]
async fn a_store_that_says_not_yet_leaves_the_answer_for_later() {
    for website in [false, true] {
        let computer = Computer::new(true);
        let planes = computer.start();
        NotYet::guard(&planes);
        let option = if website {
            ask_website(&planes).await;
            WEBSITE_ALWAYS
        } else {
            ask_and_leave(&planes).await;
            "allow_always"
        };
        let _reader = reader(&planes);
        computer.answer("el_1", option);
        planes.consent_drain.look();
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(allowed(&planes), []);
        assert_eq!(computer.approvals.unacknowledged(), ["el_1"]);
        assert!(computer.approvals.record("el_1")["execution"].is_null());

        let removals = &planes.management.agent_grants().revoke_drain;
        removals.finish_for_test();
        all_acknowledged(&computer.approvals).await;
        let expected = if website { site() } else { editor() };
        assert_eq!(allowed(&planes), [expected]);
        let card = planes.consent.raised("el_1").unwrap();
        assert_ne!(
            card.lifecycle.website_effect,
            Some(crate::cingulate_client::desk::WebsiteEffect::NotApplied)
        );
    }
}
