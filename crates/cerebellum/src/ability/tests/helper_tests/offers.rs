use super::*;
use crate::cingulate_client::{
    desk::ConsentDesk,
    features::CingulateFeatures,
    live_call::{CallHold, LiveCall},
    ScriptedCingulate,
};
use cerebellum_ability::{cursor::MailChoicesCursor, mailboxes::MacMailPick};
use subc_protocol::{
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    Principal,
};

fn live_call(session: &str) -> LiveCall {
    struct Held;
    impl CallHold for Held {
        fn held(&self) -> bool {
            true
        }
    }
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
    LiveCall::new(Some(&stamp), Arc::new(Held)).unwrap()
}

fn calendar_reach() -> Reach {
    Reach {
        apps: vec![],
        sites: vec![],
        stores: vec![Token::Calendar.as_str().into()],
    }
}

async fn offer(planes: &Planes, request_kind: PickRequest) -> Result<OfferedPicks, PickError> {
    let reach = calendar_reach();
    let gate = Arc::new(TerminalArbiter::new(request(json!({"method":"fixture"}))));
    if request_kind == PickRequest::AttendedCall {
        let peer = ScriptedCingulate::new();
        peer.report_features(Some(CingulateFeatures {
            card_picks: true,
            card_presence: true,
            ..Default::default()
        }));
        let desk = ConsentDesk::new(Arc::new(peer));
        let live = live_call("sc_test");
        let session = desk.session(&live).await.unwrap();
        return OfferedPicks::read_attended_miss(
            &session,
            planes,
            &facts("prefrontal"),
            gate,
            &reach,
            |_| None,
        )
        .await;
    }
    OfferedPicks::read(
        planes,
        &facts("prefrontal"),
        gate,
        &reach,
        request_kind,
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
        let live = live_call("sc_test");
        let session = desk.session(&live).await.unwrap();
        let gate = Arc::new(TerminalArbiter::new(request(json!({"method":"fixture"}))));
        let error = OfferedPicks::read_attended_miss(
            &session,
            &planes,
            &facts("prefrontal"),
            gate,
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
        let live = live_call(if no_expiry { "sc_second" } else { "sc_first" });
        let mut session = desk.session(&live).await.unwrap();
        let offer = OfferedPicks::read_attended_miss(
            &session,
            &planes,
            &facts("prefrontal"),
            Arc::new(TerminalArbiter::new(request(json!({"method":"fixture"})))),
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
            .map(|option| option.label.as_str())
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

#[tokio::test]
async fn desktop_fda_pick_needs_setup_until_permission_is_granted() {
    let account = mail_choice("00000000-0000-0000-0000-000000000001", "Work");
    let (planes, fake) = fixture_helper(Config {
        status: PermissionStatus::PermissionMissing,
        result: mail_page(
            std::slice::from_ref(&account),
            std::slice::from_ref(&account),
            true,
        ),
        ..Config::default()
    });
    let facts = facts("prefrontal");
    let pick = || {
        planes.management.abilities.offer_choices(
            &planes.browser,
            &facts,
            Arc::new(TerminalArbiter::new(request(json!({"method":"fixture"})))),
            Token::Mail,
            PickRequest::DesktopChoices,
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
    assert_eq!(choices[0].id, account.id);
    assert_eq!(choices[0].label, account.label);
    assert_eq!(methods(&fake), ["status", "setup", "status", "choices"]);
}

fn mail_choice(uuid: &str, name: &str) -> ScopeChoice {
    let address = "account@example.invalid";
    ScopeChoice {
        id: MacMailPick::encode(uuid, name, address).unwrap(),
        label: name.into(),
        detail: Some(address.into()),
        kind: None,
        account: Some("Fixture".into()),
    }
}

fn mail_page(page: &[ScopeChoice], offer: &[ScopeChoice], terminal: bool) -> Value {
    let key = Token::Mail.info().scope_key;
    let revision = MailChoicesCursor::revision_for(key, offer);
    let cursor = MailChoicesCursor::encode(
        key,
        revision,
        page.last().map(|choice| choice.id.as_str()),
        terminal,
    )
    .unwrap();
    let choices: Vec<_> = page
        .iter()
        .map(|choice| {
            let mut wire = serde_json::to_value(choice).unwrap();
            if let Some(account) = &choice.account {
                wire["account"] = json!(account);
            }
            wire
        })
        .collect();
    json!({"choices": choices, "next_cursor": cursor})
}

async fn offer_mail(replies: Vec<Value>) -> (Result<Vec<ScopeChoice>, PickError>, Arc<Fake>) {
    let (planes, fake) = fixture_helper(Config {
        choice_replies: replies.into_iter().map(Some).collect(),
        ..Config::default()
    });
    let result = planes
        .management
        .abilities
        .offer_choices(
            &planes.browser,
            &facts("prefrontal"),
            Arc::new(TerminalArbiter::new(request(json!({"method":"fixture"})))),
            Token::Mail,
            PickRequest::Grant,
        )
        .await;
    (result, fake)
}

fn assert_mail_source_refusal(result: Result<Vec<ScopeChoice>, PickError>) {
    assert_eq!(
        result.unwrap_err(),
        PickError::StoreUnavailable {
            token: Token::Mail.as_str().into(),
            reason: "ability_source_failed",
        }
    );
}

#[tokio::test]
async fn mail_choices_refuse_the_same_account_uuid_across_pages_ignoring_case() {
    let first = mail_choice("00000000-0000-0000-0000-00000000000A", "Old");
    let same = mail_choice("00000000-0000-0000-0000-00000000000a", "New");
    assert!(first.id < same.id);
    let offer = [first, same];
    let (result, fake) = offer_mail(vec![
        mail_page(&offer[..1], &offer, false),
        mail_page(&offer[1..], &offer, true),
    ])
    .await;
    assert_mail_source_refusal(result);
    assert_eq!(methods(&fake), ["status", "choices", "choices"]);
}

#[tokio::test]
async fn mail_choices_require_exact_cursor_positions_and_a_complete_offer_revision() {
    let offer = [
        mail_choice("00000000-0000-0000-0000-000000000001", "First"),
        mail_choice("00000000-0000-0000-0000-000000000002", "Second"),
    ];
    let first = mail_page(&offer[..1], &offer, false);
    let last = mail_page(&offer[1..], &offer, true);
    let (result, fake) = offer_mail(vec![first.clone(), last.clone()]).await;
    assert_eq!(
        result
            .unwrap()
            .iter()
            .map(|choice| &choice.id)
            .collect::<Vec<_>>(),
        [&offer[0].id, &offer[1].id]
    );
    assert_eq!(
        fake.frames.lock().unwrap()[2]["cursor"],
        first["next_cursor"]
    );

    let (result, _) = offer_mail(vec![mail_page(&[], &[], true)]).await;
    assert!(result.unwrap().is_empty());

    let mut missing = last.clone();
    missing.as_object_mut().unwrap().remove("next_cursor");
    let mut malformed = last.clone();
    malformed["next_cursor"] = json!("!");
    let mut wrong_last = last.clone();
    wrong_last["next_cursor"] = mail_page(&offer[..1], &offer, true)["next_cursor"].clone();
    let mut changed_fields = last;
    changed_fields["choices"][0]["account"] = json!("Changed");
    let changed_revision = mail_page(&offer[1..], &offer[1..], true);
    for bad_end in [
        missing.clone(),
        malformed,
        wrong_last,
        changed_fields,
        changed_revision,
        mail_page(&[], &[], true),
    ] {
        let (result, _) = offer_mail(vec![first.clone(), bad_end]).await;
        assert_mail_source_refusal(result);
    }
    for bad_single in [missing, mail_page(&offer[..1], &offer, true)] {
        let (result, _) = offer_mail(vec![bad_single]).await;
        assert_mail_source_refusal(result);
    }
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
        assert_eq!(error, PickError::SetupDeclined);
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
        assert_eq!(error.remedy(), None);
        assert_eq!(methods(&fake), expected);
    }
}
