#[cfg(unix)]
use super::app_planes;
use super::{drain_call, wire_reply};
use crate::cingulate_client::desk::{Ending as CardEnding, RegistryStore};
use crate::cingulate_client::{wire, ScriptedAnswer};
#[cfg(unix)]
use crate::computer_grants::tests::with_live;
use crate::computer_grants::tests::{context, until, until_with_timeout, CardService, TestCarrier};
use crate::computer_grants::{
    ComputerGrants, LoginAnswer, LoginCapability, LoginConsent, LoginConsentRequest,
    QuestionCarrier, CONSENT_PARK_LIMIT,
};
use crate::test_support::HANG_GUARD;
use crate::Planes;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
#[cfg(unix)]
use std::{
    fs,
    path::{Path, PathBuf},
};

// These login-import tests use the system sqlite3 program and macOS/Linux
// browser paths. Run them on Windows when Cerebellum ports login import and
// controlled browser sessions for the alpha release.
#[cfg(unix)]
fn sqlite(path: &Path, sql: &str) -> String {
    let output = std::process::Command::new("/usr/bin/sqlite3")
        .arg(path)
        .arg(sql)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[cfg(unix)]
fn two_browser_plan(root: &Path) -> crate::login_import::LoginImportPlan {
    fs::create_dir_all(root.join("managed/profile")).unwrap();
    let executable = root.join("browser");
    fs::write(&executable, "fixture executable").unwrap();
    let sources: Vec<_> = [("first", "First", "6669727374"), ("second", "Second", "7365636F6E64")].into_iter().map(|(id, name, encrypted)| {
        let path = root.join("data").join(id).join("Default/Cookies");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        if !path.exists() { sqlite(&path, &format!("CREATE TABLE cookies(host_key TEXT NOT NULL,name TEXT NOT NULL,path TEXT NOT NULL,has_expires INTEGER NOT NULL,encrypted_value BLOB NOT NULL,value TEXT NOT NULL DEFAULT ''); INSERT INTO cookies VALUES('.example.com','session','/',1,X'{encrypted}','');")); }
        crate::login_import::BrowserSource { id, display_name: name, data_directory: id.into(), executable: executable.clone() }
    }).collect();
    let crate::login_import::PreparedImport::Ready(plan) = crate::login_import::prepare_import(
        "https://example.com",
        "test-project",
        &executable,
        crate::login_import::DurableProfileLocation {
            managed_root: root.join("managed"),
            profile_directory: root.join("managed/profile"),
        },
        crate::login_import::ImportSettings::for_test(
            PathBuf::from("/usr/bin/sqlite3"),
            root.join("data"),
            root.join("safari"),
            sources,
        ),
    ) else {
        panic!("the isolated import plan is ready");
    };
    assert_eq!(
        plan.presence()
            .iter()
            .filter(|source| source.transfer == "available")
            .count(),
        2
    );
    plan
}

/// Start at the prepared-plan boundary without inspecting the operator's browsers.
#[cfg(unix)]
async fn invoke_plan(
    planes: &Planes,
    plan: crate::login_import::LoginImportPlan,
    _corr: u64,
) -> Value {
    let (writer, _rx) = tokio::sync::mpsc::channel(8);
    let mut facts = planes.routes.get(1, 1).unwrap();
    facts.identity.witness = cerebellum_core::dispatch_witness::DispatchWitness::armed();
    with_live(crate::complete_login_import(
        planes, &facts, &writer, 1, 1, plan, None,
    ))
    .await
}

#[cfg(unix)]
#[tokio::test]
async fn late_import_approval_copies_the_selected_browser_and_reports_execution() {
    let planes = app_planes();
    planes
        .management
        .apps
        .computer_grants()
        .set_login_park_limit(Duration::from_millis(10));
    let service = planes.consent_test.as_ref().unwrap();
    let plan = two_browser_plan(service.scratch());
    let pending = invoke_plan(&planes, plan, 10).await;
    assert_eq!(pending["outcome"], "consent_pending");
    let card = service.card(1, 1).await;
    assert!(service.answer(
        card.header.corr,
        ScriptedAnswer::Answered(json!({"decision":"transfer:second"}))
    ));
    drain_call(&planes, 1, 1).await;
    let reply = invoke_plan(&planes, two_browser_plan(service.scratch()), 11).await;
    assert_eq!(reply["outcome"], "transferred", "{reply}");
    assert_eq!(reply["browser"], "second");
    let copied = sqlite(
        &service.scratch().join("managed/profile/Default/Cookies"),
        "SELECT hex(encrypted_value) FROM cookies WHERE name='session';",
    );
    assert_eq!(
        copied.trim(),
        "7365636F6E64",
        "the first browser must not be substituted for the person's choice"
    );
    let calls = service.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|(method, _)| method == wire::CONSENT_REQUEST)
            .count(),
        1
    );
    let reports: Vec<_> = calls
        .iter()
        .filter(|(method, _)| method == wire::CONSENT_REPORT_EXECUTION)
        .collect();
    assert_eq!(reports.len(), 1);
    assert_eq!(
        reports[0].1,
        json!({"elicitation_id":"el_test_1","execution":"executed"})
    );
    crate::browser::validate_browser_result(crate::management::IMPORT_LOGIN, &reply).unwrap();
}

/// The person says yes on a card of a Fonso that was deleted while it was open.
#[cfg(unix)]
#[tokio::test]
async fn an_import_for_a_deleted_fonso_copies_no_sign_in() {
    for deleted in [false, true] {
        let planes = app_planes();
        let service = planes.consent_test.as_ref().unwrap();
        let call = invoke_plan(&planes, two_browser_plan(service.scratch()), 13);
        let answer = async {
            let card = service.card(1, 1).await;
            if deleted {
                planes.deleted_fonsos.agents().insert("test-project");
            }
            assert!(service.answer(
                card.header.corr,
                ScriptedAnswer::Answered(json!({"decision":"transfer:second"}))
            ));
        };
        let (reply, ()) = tokio::join!(call, answer);
        let outcome = if deleted { "cancelled" } else { "transferred" };
        assert_eq!(reply["outcome"], outcome, "{reply}");
        let cookies = service.scratch().join("managed/profile/Default/Cookies");
        assert_eq!(cookies.exists(), !deleted);
        crate::browser::validate_browser_result(crate::management::IMPORT_LOGIN, &reply).unwrap();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn new_import_endings_pass_result_schema_enforcement() {
    for ending in [
        "consent_unavailable",
        "unrecognized_answer",
        "question_withdrawn",
    ] {
        let planes = app_planes();
        let service = planes.consent_test.as_ref().unwrap();
        if ending == "consent_unavailable" {
            let mut facts = planes.routes.get(1, 1).unwrap();
            facts.scope = None;
            planes.routes.insert(1, 1, facts);
        }
        let plan = two_browser_plan(service.scratch());
        let call = invoke_plan(&planes, plan, 12);
        let answer = async {
            if ending == "consent_unavailable" {
                return;
            }
            let card = service.card(1, 1).await;
            if ending == "unrecognized_answer" {
                assert!(service.answer(
                    card.header.corr,
                    ScriptedAnswer::Answered(json!({"decision":"future-choice"}))
                ));
            } else {
                let conversation = planes.routes.get(1, 1).unwrap().identity.conversation_key;
                crate::revoke_scope(&planes, &std::collections::BTreeSet::from([conversation]))
                    .await;
            }
        };
        let (reply, ()) = tokio::join!(call, answer);
        assert_eq!(reply["outcome"], ending, "{reply}");
        crate::browser::validate_browser_result(crate::management::IMPORT_LOGIN, &reply)
            .expect("the ending must not be withheld");
    }
}

#[tokio::test]
async fn revoked_login_cards_cannot_reappear_after_registry_restart() {
    let fixture = cerebellum_browser::for_tests::capture_fixture::fixture();
    let planes = crate::tests::capture_planes(&fixture);
    planes
        .management
        .apps
        .computer_grants()
        .set_login_park_limit(Duration::from_millis(10));
    let service = planes.consent_test.as_ref().unwrap();
    let request = crate::tests::capture_request_frame(
        15,
        json!({"credential_domain":"ollama.com","account":"work","fetch_url":"https://ollama.com/settings","login_url":"https://ollama.com/signin"}),
    );
    let (writer, mut rx) = tokio::sync::mpsc::channel(8);
    crate::handle_frame(request, &writer, &planes)
        .await
        .unwrap();
    assert_eq!(wire_reply(&mut rx).await["outcome"], "consent_pending");
    let card = service.card(4, 1).await;
    assert!(service.answer(
        card.header.corr,
        ScriptedAnswer::Answered(json!({"decision":"allow"}))
    ));
    let facts = planes.routes.get(4, 1).unwrap();
    crate::revoke_scope(
        &planes,
        &std::collections::BTreeSet::from([facts.identity.conversation_key.clone()]),
    )
    .await;
    let store = Arc::new(crate::cingulate_client::desk::FileRegistryStore::new(
        service.scratch().join("registry.json"),
    ));
    let persisted_after_revocation = store.load().unwrap();
    let rebuilt = Planes::with_cingulate_for_test(
        Arc::new(crate::HealthState::default()),
        None,
        Arc::new(service.clone()),
        store,
    );
    rebuilt.routes.insert(4, 1, facts);
    let before = service.calls().len();
    drain_call(&rebuilt, 4, 1).await;
    assert!(!rebuilt.consent.has_single_use_approvals());
    assert!(
        persisted_after_revocation.is_empty(),
        "revocation must save the empty registry"
    );
    assert_eq!(
        service.calls().len(),
        before,
        "an ended session must open no consent route after restart"
    );
    assert!(fixture.vault.request_params().is_empty());
}

fn login_request(carrier: Arc<dyn QuestionCarrier>) -> LoginConsentRequest {
    let consent = context(carrier.clone());
    LoginConsentRequest {
        conversation_key: consent.caller.conversation_key,
        capability: LoginCapability::CaptureLogin,
        parameters: "login-parameters".into(),
        carrier,
        cancel: None,
        drain: consent.drain,
        route: consent.route,
        park_guard: None,
    }
}

fn login_body() -> Value {
    crate::login_capture::consent_question(&crate::login_capture::CaptureRequest {
        credential_domain: "ollama.com".into(),
        account: "work".into(),
        fetch_url: "https://ollama.com/settings".into(),
        login_url: "https://ollama.com/signin".into(),
    })
}

#[tokio::test]
async fn login_holder_takes_the_drain_approval_without_a_second_request() {
    let service = CardService::new();
    service.defer_awaits();
    let carrier = TestCarrier::new(&service);
    let grants = Arc::new(ComputerGrants::in_memory());
    let request = login_request(carrier.clone());
    let holder_grants = grants.clone();
    let holder =
        tokio::spawn(async move { holder_grants.require_login(request, login_body).await });
    let card = service.card(1, 1).await;
    until(|| {
        service
            .calls()
            .iter()
            .any(|(method, _)| method == wire::CONSENT_AWAIT)
    })
    .await;
    assert!(service.answer(
        card.header.corr,
        ScriptedAnswer::Answered(json!({"decision":"allow"}))
    ));
    let drain = crate::consent_drain::ConsentDrain::default();
    grants.register_drain(&drain);
    drain
        .run(&carrier.desk(), &carrier.live().unwrap())
        .await
        .unwrap();
    let consent = tokio::time::timeout(HANG_GUARD, holder)
        .await
        .unwrap()
        .unwrap();
    let LoginConsent::Ended(answer) = consent else {
        panic!("the stored approval answers the holder");
    };
    assert!(answer.taken_approval);
    assert_eq!(answer.elicitation_id.as_deref(), Some("el_test_1"));
    assert_eq!(
        answer.ending,
        CardEnding::Granted {
            choice_id: "allow".into()
        }
    );
    assert_eq!(
        service
            .calls()
            .iter()
            .filter(|(method, _)| method == wire::CONSENT_REQUEST)
            .count(),
        1
    );
    assert!(!carrier.desk().has_single_use_approvals());
}

#[tokio::test(start_paused = true)]
async fn a_login_call_that_loses_its_approval_parks_no_longer_than_one_allowance() {
    let service = CardService::new();
    let carrier = TestCarrier::new(&service);
    let grants = Arc::new(ComputerGrants::in_memory());
    let call = || {
        let grants = grants.clone();
        let request = login_request(carrier.clone());
        tokio::spawn(async move {
            let start = tokio::time::Instant::now();
            (
                grants.require_login(request, login_body).await,
                start.elapsed(),
            )
        })
    };
    let first = call();
    let card = service
        .card_with_timeout(1, 1, Duration::from_secs(10))
        .await;
    let second = call();
    until_with_timeout(
        || {
            service
                .calls()
                .iter()
                .filter(|(method, _)| method == wire::CONSENT_AWAIT)
                .count()
                == 2
        },
        Duration::from_secs(10),
    )
    .await;
    tokio::time::sleep(Duration::from_secs(100)).await;
    assert!(service.answer(
        card.header.corr,
        ScriptedAnswer::Answered(json!({"decision":"allow"}))
    ));
    let results = [first.await.unwrap(), second.await.unwrap()];
    let pending = results
        .iter()
        .find(|(consent, _)| matches!(consent, LoginConsent::Pending { .. }))
        .expect("one approval admits only one holder");
    assert_eq!(
        pending.1, CONSENT_PARK_LIMIT,
        "losing the election must not renew the park deadline"
    );
    assert!(results.iter().any(|(consent, _)| matches!(
        consent,
        LoginConsent::Ended(LoginAnswer {
            ending: CardEnding::Granted { .. },
            taken_approval: true,
            ..
        })
    )));
}

#[tokio::test]
async fn capture_endings_keep_their_reply_words_and_no_agent_is_not_withheld() {
    for (ending, expected, reason) in [
        ("allow", "capture_pending", None),
        ("deny", "capture_consent_not_given", Some("deny")),
        (
            "future-choice",
            "capture_consent_not_given",
            Some("unrecognized_answer"),
        ),
        ("no_answer", "capture_consent_not_given", Some("no_answer")),
        (
            "not_put_to_anyone",
            "capture_consent_not_given",
            Some("not_put_to_anyone"),
        ),
        (
            "undeliverable",
            "capture_consent_not_given",
            Some("undeliverable"),
        ),
        (
            "withdrawn",
            "capture_consent_not_given",
            Some("question_withdrawn"),
        ),
        ("unscoped", "consent_unavailable", Some("no_agent_session")),
    ] {
        let fixture = cerebellum_browser::for_tests::capture_fixture::fixture();
        let planes = crate::tests::capture_planes(&fixture);
        let service = planes.consent_test.as_ref().unwrap();
        if ending == "unscoped" {
            let mut facts = planes.routes.get(4, 1).unwrap();
            facts.scope = None;
            planes.routes.insert(4, 1, facts);
        }
        let request = crate::tests::capture_request_frame(
            17,
            json!({"credential_domain":"ollama.com","account":"work","fetch_url":"https://ollama.com/settings","login_url":"https://ollama.com/signin"}),
        );
        let (writer, mut rx) = tokio::sync::mpsc::channel(8);
        crate::handle_frame(request, &writer, &planes)
            .await
            .unwrap();
        if ending != "unscoped" {
            let card = service.card(4, 1).await;
            if ending == "withdrawn" {
                service.withdraw_card("el_test_1");
            } else {
                let outcome = match ending {
                    "no_answer" => ScriptedAnswer::NoAnswer,
                    "not_put_to_anyone" => ScriptedAnswer::NotPutToAnyone,
                    "undeliverable" => ScriptedAnswer::Undeliverable,
                    _ => ScriptedAnswer::Answered(json!({"decision":ending})),
                };
                assert!(service.answer(card.header.corr, outcome));
            }
        }
        let reply = wire_reply(&mut rx).await;
        assert_eq!(reply["outcome"], expected, "{ending}: {reply}");
        if let Some(reason) = reason {
            assert_eq!(
                if ending == "unscoped" {
                    &reply["detail"]["reason"]
                } else {
                    &reply["reason"]
                },
                reason,
                "{ending}: {reply}"
            );
        }
        crate::browser::validate_browser_result(crate::management::CAPTURE_LOGIN, &reply)
            .expect("the ending must pass the closed result schema");
        assert!(
            rx.try_recv().is_err(),
            "no card belongs on the inbound route"
        );
        if ending != "allow" {
            assert!(fixture.vault.request_params().is_empty());
        } else {
            assert_eq!(
                crate::tests::capture_late(&planes, 17).await["result"]["outcome"],
                "captured"
            );
        }
    }
}
