use super::*;
use crate::cingulate_client::{desk::ConsentDesk, features::CingulateFeatures, ScriptedCingulate};
use crate::test_support::live_call::{inbound_call, InboundCallFixture};
use subc_protocol::{
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    Principal,
};

fn live_call(session: &str) -> InboundCallFixture {
    let stamp = ScopeStamp::new(
        Principal::Reserved {
            module_id: "prefrontal".into(),
        },
        session,
        1,
        ScopeKind::Head,
    )
    .with_attributes(ScopeAttributes::new().with_agent_id(Some("agent-alf".into())))
    .with_owner_authorized(true);
    inbound_call(Some(&stamp))
}

fn reach_of(token: Token) -> Reach {
    Reach {
        mail_address: false,
        app_commands: vec![],
        apps: vec![],
        sites: vec![],
        stores: vec![token.as_str().into()],
    }
}

fn calendar_reach() -> Reach {
    reach_of(Token::Calendar)
}

async fn offer(planes: &Planes, request_kind: PickRequest) -> Result<OfferedPicks, PickError> {
    offer_of(planes, request_kind, Token::Calendar).await
}

async fn offer_of(
    planes: &Planes,
    request_kind: PickRequest,
    token: Token,
) -> Result<OfferedPicks, PickError> {
    let reach = reach_of(token);
    let gate = Arc::new(TerminalArbiter::new(request(json!({"method":"fixture"}))));
    if request_kind == PickRequest::AttendedCall {
        let peer = ScriptedCingulate::new();
        peer.report_features(Some(CingulateFeatures {
            card_picks: true,
            card_presence: true,
            ..Default::default()
        }));
        let desk = ConsentDesk::new(Arc::new(peer));
        let (live, _guard) = live_call("sc_test");
        let session = desk.session(&live).await.unwrap();
        return OfferedPicks::read_attended_miss(
            &session,
            planes
                .ability_pick_source()
                .for_call(&facts("prefrontal"), gate),
            &reach,
            |_| None,
        )
        .await;
    }
    OfferedPicks::read(
        planes
            .ability_pick_source()
            .for_call(&facts("prefrontal"), gate),
        &reach,
        request_kind,
        None,
        |_| None,
    )
    .await
}

fn methods(fake: &Fake) -> Vec<String> {
    fake.frames
        .lock()
        .unwrap()
        .iter()
        .map(|frame| frame["method"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn unsupported_turn_on_refuses_before_reading_any_personal_store_or_filing_a_card() {
    use crate::cingulate_client::desk::NoCard;

    for (card_picks, card_presence) in [(false, false), (true, false), (false, true)] {
        let (planes, fake) = fixture_helper(Config {
            status: PermissionStatus::Undecided,
            prompting: true,
            ..Config::default()
        });
        let peer = ScriptedCingulate::new();
        peer.report_features(Some(CingulateFeatures {
            card_picks,
            card_presence,
            ..Default::default()
        }));
        let desk = ConsentDesk::new(Arc::new(peer.clone()));
        let (live, _guard) = live_call("sc_test");
        let session = desk.session(&live).await.unwrap();
        let gate = Arc::new(TerminalArbiter::new(request(json!({"method":"fixture"}))));
        let error = OfferedPicks::read_attended_miss(
            &session,
            planes
                .ability_pick_source()
                .for_call(&facts("prefrontal"), gate),
            &calendar_reach(),
            |_| panic!("unsupported turn-on is not built"),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code(), Some("ability_card_unsupported"));
        assert_eq!(
            session.check_ability_turn_on(),
            Err(NoCard::AbilityCardUnsupported)
        );
        assert!(methods(&fake).is_empty());
        assert_eq!(fake.starts.load(Ordering::SeqCst), 0);
        assert!(peer.calls().is_empty());
        assert!(desk.unapplied(live.session()).is_empty());
        assert!(rows(&planes).await.is_empty());
    }
}

#[tokio::test]
async fn person_stop_takes_back_an_ability_card_and_the_next_call_asks_again() {
    use crate::cingulate_client::{
        card,
        desk::{program::PERSON_STOP, InCall, LetGo},
        wire, Reply,
    };
    use cerebellum_ability::package::{builtin_manifest, parse_builtin};

    let package = parse_builtin(builtin_manifest(Token::Calendar)).unwrap();
    let (planes, _) = fixture_helper(Config {
        result: json!({"choices":[{"id":"EDS-Calendar-UID", "label":"Work"}]}),
        ..Config::default()
    });
    let picks = offer(&planes, PickRequest::AttendedCall).await.unwrap();
    let before = rows(&planes).await;
    let peer = ScriptedCingulate::new();
    peer.report_features(Some(CingulateFeatures {
        card_picks: true,
        card_presence: true,
        ..Default::default()
    }));
    peer.then(
        wire::CONSENT_REQUEST,
        Reply::Result(json!({"elicitation_id":"old-card"})),
    )
    .then(wire::CONSENT_AWAIT, Reply::Hang)
    .then(
        wire::CONSENT_WITHDRAW,
        Reply::Result(json!({"elicitation_id":"old-card","state":"withdrawn"})),
    )
    .then(
        wire::CONSENT_ANSWERS,
        Reply::Result(json!({"cursor":1,"records":[{
            "elicitation_id":"old-card", "state":"answered", "answered_choice_id":"allow"
        }]})),
    )
    .then(wire::CONSENT_ACK, Reply::Result(json!({"cursor":1})))
    .then(
        wire::CONSENT_REQUEST,
        Reply::Result(json!({"elicitation_id":"new-card"})),
    );
    let desk = ConsentDesk::new(Arc::new(peer.clone()));
    let (live, _guard) = live_call("sc_test");
    let mut session = desk.session(&live).await.unwrap();
    let (subject, request) = card::ability_turn_on("agent-alf", None, &package, &picks);
    let id = session.raise(request, &subject).await.unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let wait = session.park(&id, std::time::Duration::from_secs(60), async {
        stop.store(true, Ordering::Release);
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        LetGo::Detach
    });
    assert_eq!(
        PERSON_STOP.scope(Arc::clone(&stop), wait).await,
        InCall::Cancelled
    );
    assert!(desk.raised(&id).is_none());
    let late = session
        .drain_answers(&mut |_, _, _| panic!("a stopped card cannot be applied"))
        .await
        .unwrap();
    assert_eq!(late.ignored, [id]);
    assert_eq!(
        rows(&planes).await,
        before,
        "a stopped card must not add a grant"
    );
    let (subject, request) = card::ability_turn_on("agent-alf", None, &package, &picks);
    assert_eq!(session.raise(request, &subject).await.unwrap(), "new-card");
    assert_eq!(
        peer.methods(),
        [
            wire::CONSENT_REQUEST,
            wire::CONSENT_AWAIT,
            wire::CONSENT_WITHDRAW,
            wire::CONSENT_ANSWERS,
            wire::CONSENT_ACK,
            wire::CONSENT_REQUEST
        ]
    );
}

#[tokio::test]
async fn ability_turn_on_matches_the_pinned_cingulate_request() {
    use crate::cingulate_client::{card, wire, Reply};
    use cerebellum_ability::package::{builtin_manifest, parse_builtin};
    use sha2::{Digest, Sha256};

    let package = parse_builtin(builtin_manifest(Token::Calendar)).unwrap();
    let (planes, _) = fixture_helper(Config {
        result: json!({"choices":[{"id":"EDS-Calendar-UID", "label":"Work"}]}),
        ..Config::default()
    });
    let peer = ScriptedCingulate::new();
    let desk = ConsentDesk::new(Arc::new(peer.clone()));
    let golden = include_bytes!("../../../../tests/vectors/ability-access-v1/ability-turn-on.json");
    let sums = include_str!("../../../../tests/vectors/ability-access-v1/SHA256SUMS");
    assert!(sums
        .lines()
        .any(|line| line == format!("{:x}  ability-turn-on.json", Sha256::digest(golden))));

    for (index, no_expiry) in [false, true].into_iter().enumerate() {
        peer.report_features(Some(CingulateFeatures {
            card_picks: true,
            card_presence: true,
            no_expiry,
            ..Default::default()
        }));
        let ask_id = format!("el_{index}");
        peer.then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id": ask_id})),
        );
        let (live, _guard) = live_call(if no_expiry { "sc_second" } else { "sc_first" });
        let mut session = desk.session(&live).await.unwrap();
        let offer = OfferedPicks::read_attended_miss(
            &session,
            planes.ability_pick_source().for_call(
                &facts("prefrontal"),
                Arc::new(TerminalArbiter::new(request(json!({"method":"fixture"})))),
            ),
            &calendar_reach(),
            |_| None,
        )
        .await
        .unwrap();
        let (subject, request) = card::ability_turn_on("agent-alf", None, &package, &offer);
        assert_eq!(session.raise(request, &subject).await.unwrap(), ask_id);
        let (method, params) = &peer.calls()[index];
        assert_eq!(wire::envelope(method, params.clone()), golden.as_slice());
        assert_eq!(params["dedup_key"], subject);
        assert_eq!(params["require_presence"], true);

        // The base validator predates the card-picks extension. Check the
        // generic request with only that extension removed.
        let mut base = params.clone();
        for extension in ["require_presence", "card_picks", "picks_digest"] {
            base.as_object_mut().unwrap().remove(extension);
        }
        crate::consent_card::core_verdict(&base).unwrap();
        let raised = desk.raised(&ask_id).unwrap();
        assert_eq!(raised.kind, card::CardKind::AbilityTurnOn);
        assert_eq!(raised.subject, subject);
        assert_eq!(raised.grant_ids, ["allow"]);
        assert_eq!(raised.decline_id, "decline");
    }
}

#[tokio::test]
async fn reads_every_helper_page_and_disambiguates_across_page_boundaries() {
    let next = cerebellum_ability::page::build_choices_page(
        Token::Calendar,
        "calendar",
        Some(1),
        None,
        ["a", "b"].map(|id| ScopeChoice {
            id: id.into(),
            label: "Work".into(),
            account: None,
            kind: None,
            detail: None,
        }),
    )
    .unwrap()
    .next_cursor
    .unwrap();
    let (planes, fake) = fixture_helper(Config {
        choice_replies: [
            Some(json!({"choices":[{"id":"a","label":"Work","account":"iCloud"}],"next_cursor":next})),
            Some(json!({"choices":[{"id":"b","label":"Work","account":"iCloud"}]})),
        ].into(),
        ..Config::default()
    });
    let offer = offer(&planes, PickRequest::Grant).await.unwrap();
    assert_eq!(methods(&fake), ["status", "choices", "choices"]);
    assert_eq!(fake.frames.lock().unwrap()[1]["key"], "calendar");
    assert_eq!(fake.frames.lock().unwrap()[2]["cursor"], next);
    let options = &offer.card_picks.sections[0].options;
    assert_eq!(
        options
            .iter()
            .map(|option| option.label.english())
            .collect::<Vec<_>>(),
        ["Work · iCloud · 1", "Work · iCloud · 2"]
    );
    assert_eq!(
        offer.target("calendar", &options[1].id),
        Some(&Target::Store {
            token: Token::Calendar,
            id: "b".into()
        })
    );
}

/// Before the person agrees, a Messages card only learns whether the store can
/// be read: the helper is asked for its status and never for choices, so no
/// name, number or address can reach the card. Its answer is checked the same
/// way.
#[tokio::test]
async fn a_messages_card_checks_readiness_without_listing_a_single_chat() {
    use crate::ability_grants::turn_on::FreshChoices;

    let person = "private-marker@example.com";
    let (planes, fake) = fixture_helper(Config {
        result: json!({"choices":[
            {"id":"all","label":"All chats"},
            {"id":format!("h:{person}"),"label":person}]}),
        ..Config::default()
    });
    let card = offer_of(&planes, PickRequest::AttendedCall, Token::Messages)
        .await
        .unwrap();
    assert_eq!(methods(&fake), ["status"]);
    let sent = json!(card.card_picks);
    crate::cingulate_client::double::card_picks::decode(&sent).unwrap();
    assert_eq!(sent["sections"][0]["options"].as_array().unwrap().len(), 1);
    assert_eq!(sent["sections"][0]["options"][0]["label"], "All chats");

    let facts = facts("prefrontal");
    let listed = planes
        .ability_pick_source()
        .for_call(
            &facts,
            Arc::new(TerminalArbiter::new(request(json!({"method":"fixture"})))),
        )
        .list(Token::Messages)
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "all");
    assert_eq!(methods(&fake), ["status", "status"]);

    // The settings page lists everyone, and offers "All chats" as the same
    // option id.
    let settings = offer_of(&planes, PickRequest::DesktopChoices, Token::Messages)
        .await
        .unwrap();
    assert_eq!(methods(&fake)[2..], ["status", "choices"]);
    assert_eq!(settings.card_picks.sections[0].options.len(), 2);
    assert_eq!(
        settings.card_picks.sections[0].options[0],
        card.card_picks.sections[0].options[0]
    );
}

/// A card must not promise access that would fail: when the store can't be
/// read, the call is refused before any card, for the same reason and with the
/// same remedy as before.
#[tokio::test]
async fn an_unavailable_messages_store_refuses_the_card_without_listing() {
    for (status, reason, remedy, expected) in [
        (
            PermissionStatus::PermissionMissing,
            "setup_needed",
            Some("Finish setting this up on the computer, then try again."),
            &["status", "setup"][..],
        ),
        (
            PermissionStatus::SourceMissing,
            "source_missing",
            Some("Open Messages on the computer, sign in and wait until your chats are there. Then try again."),
            &["status"][..],
        ),
        (
            PermissionStatus::FormatUnrecognized,
            "format_unrecognized",
            None,
            &["status"][..],
        ),
    ] {
        let (planes, fake) = fixture_helper(Config {
            status,
            ..Config::default()
        });
        let error = offer_of(&planes, PickRequest::AttendedCall, Token::Messages)
            .await
            .unwrap_err();
        assert_eq!(
            error,
            PickError::StoreUnavailable {
                token: Token::Messages.as_str().into(),
                reason,
            }
        );
        assert_eq!(error.remedy(), remedy);
        assert_eq!(methods(&fake), expected, "{reason}");
    }
    let (planes, fake) = fixture_helper(Config {
        start_error: true,
        ..Config::default()
    });
    let error = offer_of(&planes, PickRequest::AttendedCall, Token::Messages)
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some("ability_store_unavailable"));
    assert!(methods(&fake).is_empty());
}

#[tokio::test]
async fn desktop_fda_pick_needs_setup_until_permission_is_granted() {
    let (planes, fake) = fixture_helper(Config {
        status: PermissionStatus::PermissionMissing,
        result: json!({"choices":[{"id":"inbox","label":"Inbox"}]}),
        ..Config::default()
    });
    let facts = facts("prefrontal");
    let pick = || {
        planes.management.abilities.abilities.offer_choices(
            &planes.activity,
            &facts,
            Arc::new(TerminalArbiter::new(request(json!({"method":"fixture"})))),
            Token::Mail,
            PickRequest::DesktopChoices,
            Vec::new(),
        )
    };
    let refusal = pick().await.unwrap_err();
    assert_eq!(
        refusal,
        PickError::StoreUnavailable {
            token: Token::Mail.as_str().into(),
            reason: "setup_needed",
        }
    );
    assert_eq!(methods(&fake), ["status", "setup"]);

    fake.config.lock().unwrap().status = PermissionStatus::Granted;
    let choices = pick().await.unwrap();
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].id, "inbox");
    assert_eq!(choices[0].label, "Inbox");
    assert_eq!(methods(&fake), ["status", "setup", "status", "choices"]);
}

#[tokio::test]
async fn only_attended_calls_and_desktop_choices_may_run_setup() {
    for mode in [
        PickRequest::AttendedCall,
        PickRequest::DesktopChoices,
        PickRequest::ChoicesWithoutSetup,
        PickRequest::Grant,
    ] {
        let (planes, fake) = fixture_helper(Config {
            status: PermissionStatus::Undecided,
            prompting: true,
            setup_status: Some(PermissionStatus::Granted),
            result: json!({"choices":[{"id":"a","label":"Calendar"}]}),
            ..Config::default()
        });
        let result = offer(&planes, mode).await;
        match mode {
            PickRequest::AttendedCall | PickRequest::DesktopChoices => {
                let offer = result.unwrap();
                let id = &offer.card_picks.sections[0].options[0].id;
                assert_eq!(
                    offer.target("calendar", id),
                    Some(&Target::Store {
                        token: Token::Calendar,
                        id: "a".into(),
                    })
                );
                assert_eq!(
                    methods(&fake),
                    ["status", "setup", "proceed", "status", "choices"]
                );
            }
            PickRequest::ChoicesWithoutSetup | PickRequest::Grant => {
                let error = result.unwrap_err();
                assert_eq!(
                    error,
                    PickError::StoreUnavailable {
                        token: Token::Calendar.as_str().into(),
                        reason: "setup_needed"
                    }
                );
                assert_eq!(error.code(), Some("ability_store_unavailable"));
                assert_eq!(
                    error.remedy(),
                    Some("Finish setting this up on the computer, then try again.")
                );
                assert_eq!(methods(&fake), ["status"]);
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn declined_or_unanswered_setup_never_lists_choices() {
    for hang_after_proceed in [false, true] {
        let (planes, fake) = fixture_helper(Config {
            status: PermissionStatus::Undecided,
            prompting: true,
            setup_status: Some(PermissionStatus::Denied),
            hang_after_proceed,
            ..Config::default()
        });
        let error = offer(&planes, PickRequest::AttendedCall).await.unwrap_err();
        assert_eq!(
            error,
            PickError::SetupDeclined {
                store: Token::Calendar
            }
        );
        assert_eq!(error.code(), Some("ability_setup_declined"));
        assert_eq!(methods(&fake), ["status", "setup", "proceed"]);
    }
}

#[tokio::test(start_paused = true)]
async fn unavailable_status_or_listing_failure_refuses_the_whole_offer() {
    for (config, reason, expected) in [
        (
            Config {
                status: PermissionStatus::SourceMissing,
                ..Config::default()
            },
            "source_missing",
            &["status"][..],
        ),
        (
            Config {
                hang: true,
                ..Config::default()
            },
            "ability_source_timeout",
            &["status"][..],
        ),
        (
            Config {
                result: json!({"choices":"malformed"}),
                ..Config::default()
            },
            "ability_source_failed",
            &["status", "choices"][..],
        ),
        (
            Config {
                choice_replies: [None].into(),
                ..Config::default()
            },
            "ability_source_timeout",
            &["status", "choices"][..],
        ),
    ] {
        let (planes, fake) = fixture_helper(config);
        let error = offer(&planes, PickRequest::DesktopChoices)
            .await
            .unwrap_err();
        assert_eq!(
            error,
            PickError::StoreUnavailable {
                token: Token::Calendar.as_str().into(),
                reason
            }
        );
        // Only missing data has a next step that the person can take.
        assert_eq!(error.remedy().is_some(), reason == "source_missing");
        assert_eq!(methods(&fake), expected);
    }
}
