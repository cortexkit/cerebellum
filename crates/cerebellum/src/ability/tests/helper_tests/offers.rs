use super::*;

async fn offer(planes: &Planes, request_kind: PickRequest) -> Result<OfferedPicks, PickError> {
    let reach = Reach {
        apps: vec![],
        sites: vec![],
        stores: vec![Token::Calendar.as_str().into()],
    };
    let gate = Arc::new(TerminalArbiter::new(request(json!({"method":"fixture"}))));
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
        offer.target("calendar", "b"),
        Some(&Target::Store {
            token: Token::Calendar,
            id: "b".into()
        })
    );
}

#[tokio::test]
async fn only_attended_calls_and_desktop_choices_may_run_setup() {
    for mode in [
        PickRequest::AttendedCall,
        PickRequest::DesktopChoices,
        PickRequest::PhoneChoices,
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
                assert!(result.unwrap().target("calendar", "a").is_some());
                assert_eq!(
                    methods(&fake),
                    ["status", "setup", "proceed", "status", "choices"]
                );
            }
            PickRequest::PhoneChoices | PickRequest::Grant => {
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
