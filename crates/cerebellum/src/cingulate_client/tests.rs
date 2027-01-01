//! The client's wire and integration tests against the scripted Cingulate.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use subc_protocol::scope::{ScopeKind, ScopeStamp};
use subc_protocol::Principal;

use super::card::{fixtures::FixtureCard, phone_visible, CardKind, CardRequest, GrantCardRequest};
use super::desk::test_support::{
    answered, created, detached, legacy_card_kinds, live_call, live_call_for_stamp, pending, stamp,
    MemoryStore, Scratch, TestHold,
};
use super::desk::{
    pending_reply, Apply, ConsentDesk, DeskSession, Ending, InCall, NoCard, RaisedCard,
    RegistryStore,
};
use super::double::{Reply, ScriptedCingulate};
use super::live_call::{LiveCall, NotLive};
use super::route::CallError;
use super::subject;
use super::wire::{self, Record};
use crate::health_sentences::Sentence;

// ---------------------------------------------------------------------------
// Every card kind, as the production builders render it
// ---------------------------------------------------------------------------

/// The call key generic golden cards carry as their `requester_ref`.
const GOLDEN_CALL_KEY: &str = "pf:card-golden";

/// One card per original builder and its call-site deadline. The ability
/// turn-on card has its own vector and tests with the ability offer builder.
fn todays_cards() -> Vec<(CardKind, &'static str, Value, Duration)> {
    todays_cards_with_windows_capture(cfg!(all(windows, windows_agent_browser_reviewed)))
}

fn todays_cards_with_windows_capture(
    windows_backup: bool,
) -> Vec<(CardKind, &'static str, Value, Duration)> {
    cards_with_standing_for_capture(true, windows_backup)
}

#[test]
fn every_generic_card_fact_uses_plain_words() {
    for (kind, name, body, _) in todays_cards() {
        if kind == CardKind::SecretUse {
            continue;
        }
        for fact in body["params"]["facts"].as_array().unwrap() {
            let label = fact["label"].as_str().unwrap();
            let value = fact["value"].as_str().unwrap();
            if matches!(
                kind,
                CardKind::ProfileReidentification | CardKind::StuckProfileClearance
            ) {
                let lower = value.to_ascii_lowercase();
                for forbidden in ["module", "registry", "profile directory", "process"] {
                    assert!(
                        !lower.contains(forbidden),
                        "{name}: {label} contains {forbidden}: {value}"
                    );
                }
                if !matches!(label, "New location" | "Started") {
                    assert!(
                        !value
                            .split(|c: char| !c.is_ascii_alphanumeric())
                            .any(
                                |word| !word.is_empty() && word.bytes().all(|c| c.is_ascii_digit())
                            ),
                        "{name}: {label} contains a number: {value}"
                    );
                }
            }
            for word in value.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
                assert!(
                    !word.contains('_'),
                    "{name}: {label} contains an underscore-joined token: {value}"
                );
            }
            if label.eq_ignore_ascii_case("level") || label.eq_ignore_ascii_case("tier") {
                assert!(
                    value.parse::<u8>().is_err(),
                    "{name}: {label} contains a bare tier number: {value}"
                );
            }
        }
    }
}

fn cards_with_standing(standing: bool) -> Vec<(CardKind, &'static str, Value, Duration)> {
    cards_with_standing_for_capture(standing, cfg!(all(windows, windows_agent_browser_reviewed)))
}

fn cards_with_standing_for_capture(
    standing: bool,
    windows_backup: bool,
) -> Vec<(CardKind, &'static str, Value, Duration)> {
    use crate::authorization::{HazardClass, Severity};
    use crate::computer_grants::{AppIdentity, GrantNeed};
    use crate::consent_card::{Urgency, LOGIN_CARD_LIFETIME};
    use crate::management::PHONE_CONSENT_DEADLINE;
    use crate::website_grants::website_offer::requested_question;

    let origins = vec!["https://example.com".to_string()];
    let hazards = std::collections::BTreeSet::from([HazardClass::CredentialFormSubmit]);
    let holder = if standing {
        crate::agent_grants::GrantHolder::Head {
            agent_id: "agent-golden".into(),
        }
    } else {
        crate::agent_grants::GrantHolder::Worker {
            agent_id: "agent-golden".into(),
            scope_ref: "worker-golden".into(),
        }
    };
    let computer = crate::computer_grants::ComputerGrants::open(
        Arc::new(crate::computer_grants::InMemoryGrantStorage::new()),
        Some("machine-golden".into()),
    );
    let caller = crate::computer_grants::GrantCaller {
        holder: Some(holder.clone()),
        conversation_key: "conversation-golden".into(),
        agent_project_id: "agent-golden".into(),
        scope: None,
        durable_identity_attested: standing,
    };
    let site = |urgency| {
        requested_question(
            &origins,
            &hazards,
            Severity::new(4, true, false),
            urgency,
            &crate::permission_cards::browser_choices(
                &origins,
                &std::collections::BTreeSet::from([HazardClass::CredentialFormSubmit]),
                Severity::new(4, true, false),
                Some(&holder),
                true,
            ),
        )
    };
    let app = GrantNeed::App {
        bundle_identity: "com.example.Editor".into(),
        display_name: "Editor".into(),
        code: Arc::new(crate::computer_grants::SignedByFixtureTeam),
    };
    let team = AppIdentity {
        team_id: Some("ABCDE12345".into()),
        designated_requirement: "certificate leaf[subject.OU] = \"ABCDE12345\"".into(),
        ad_hoc: false,
        apple_anchored: false,
    };
    let presence = crate::login_import::BrowserPresence {
        browser: "chrome".into(),
        name: "Google Chrome".into(),
        persistent_rows: 1,
        session_rows: 0,
        transfer: "available",
        reason: None,
    };
    let capture = crate::login_capture::CaptureRequest {
        credential_domain: "ollama.com".into(),
        account: "work".into(),
        fetch_url: "https://ollama.com/settings".into(),
        login_url: "https://ollama.com/signin".into(),
    };
    let rebind = {
        use crate::profile::{BirthTime, ManagedRootIdentity, RebindReport, RootIdentityFacts};
        let birth_time = BirthTime {
            unix_seconds: 1_700_000_000,
            nanoseconds: 5,
        };
        let new_identity = RootIdentityFacts {
            formula: 2,
            path: "/Users/someone/Library/Application Support/cerebellum/profiles".into(),
            inode: 42,
            birth_time,
        };
        let preview = RebindReport {
            old_identity: ManagedRootIdentity::HashOnly("a1b2c3".into()),
            new_identity: new_identity.clone(),
            generation_before: 7,
            generation_after: 8,
            record_count: 3,
        };
        cerebellum_browser::for_tests::rebind_question(&new_identity.path, &preview)
    };
    let clear = {
        use crate::launch_recovery::{
            ClearPreview, ProcessReading, ProfileEvidence, SingletonLockReading,
        };
        let preview = ClearPreview {
            agent_project_id: "project-1".into(),
            profile_uuid: "7f0c2a8e-0000-4000-8000-000000000001".into(),
            sequence: 12,
            reason: crate::browser_launch::RecoveryPendingReason::AttestationUntrusted,
            launched_at: None,
            evidence: ProfileEvidence {
                processes: ProcessReading::NoneNamesDirectory { examined: 3 },
                singleton_lock: SingletonLockReading::Absent,
            },
        };
        crate::profile::managed::launch_recovery_clear_question(&preview)
    };
    let user_browser_site = cerebellum_chrome::for_tests::policy::requested_site_question(
        "https://example.net",
        3,
        &std::collections::BTreeSet::from([HazardClass::CredentialFormSubmit]),
        &crate::permission_cards::browser_choices(
            &["https://example.net".into()],
            &std::collections::BTreeSet::from([HazardClass::CredentialFormSubmit]),
            Severity::new(3, true, false),
            Some(&holder),
            true,
        ),
    );
    vec![
        (
            CardKind::WebsiteAccessInCall,
            "website-access-in-call.json",
            site(Urgency::High),
            PHONE_CONSENT_DEADLINE,
        ),
        (
            CardKind::WebsiteAccessInAdvance,
            "website-access-in-advance.json",
            site(Urgency::Normal),
            PHONE_CONSENT_DEADLINE,
        ),
        (
            CardKind::AppControl,
            "app-control.json",
            crate::computer_grants::question_body(
                &app,
                &computer.offered_choices(&caller, &app, Some(&team)),
                false,
                Some(&team),
            ),
            crate::computer_grants::APP_QUESTION_DEADLINE,
        ),
        (
            CardKind::Takeover,
            "takeover.json",
            crate::computer_grants::question_body(
                &GrantNeed::Takeover,
                &computer.offered_choices(&caller, &GrantNeed::Takeover, None),
                false,
                None,
            ),
            crate::computer_grants::TAKEOVER_QUESTION_DEADLINE,
        ),
        (
            CardKind::LoginImport,
            "login-import.json",
            cerebellum_browser::for_tests::import_question(
                "https://x.com",
                "x.com",
                &[presence],
                None,
            ),
            LOGIN_CARD_LIFETIME,
        ),
        (
            CardKind::LoginCapture,
            "login-capture.json",
            cerebellum_browser::login_capture::sample_capture_question(&capture, windows_backup),
            LOGIN_CARD_LIFETIME,
        ),
        (
            CardKind::ProfileReidentification,
            "profile-reidentification.json",
            rebind,
            PHONE_CONSENT_DEADLINE,
        ),
        (
            CardKind::StuckProfileClearance,
            "stuck-profile-clearance.json",
            clear,
            PHONE_CONSENT_DEADLINE,
        ),
        (
            CardKind::UserBrowserSite,
            "user-browser-site.json",
            user_browser_site,
            USER_BROWSER_SITE_DEADLINE,
        ),
        (
            CardKind::SecretUse,
            "secret-use.json",
            crate::login_fill_consent::secret_use_card(&crate::browser::fill::Approval {
                request_id: serde_json::from_str::<Value>(include_str!(
                    "../../tests/vectors/secret-use-v1/secret-approval-v1.json"
                ))
                .unwrap()["vectors"][0]["statements"][0]["request_id"]
                    .as_str()
                    .unwrap()
                    .into(),
                statement_b64url: serde_json::from_str::<Value>(include_str!(
                    "../../tests/vectors/secret-use-v1/secret-approval-v1.json"
                ))
                .unwrap()["vectors"][0]["statements"][0]["statement_b64url"]
                    .as_str()
                    .unwrap()
                    .into(),
                expires_at_ms: 0,
            }),
            LOGIN_CARD_LIFETIME,
        ),
    ]
}

/// How long the user-browser site card waits, as `user_browser` enforces it.
const USER_BROWSER_SITE_DEADLINE: Duration = cerebellum_chrome::for_tests::policy::CONSENT_DEADLINE;

fn request_for(kind: CardKind, body: &Value, deadline: Duration) -> FixtureCard {
    FixtureCard::from_body(kind, body, deadline, Some(GOLDEN_CALL_KEY), None)
        .unwrap_or_else(|error| panic!("{kind:?}: {error:?}"))
}

#[test]
fn legacy_generic_cards_keep_their_facts_on_the_wire() {
    let mut kinds = Vec::new();
    for (kind, name, body, deadline) in todays_cards()
        .into_iter()
        .filter(|(kind, ..)| *kind != CardKind::SecretUse)
    {
        let request = request_for(kind, &body, deadline);
        assert_eq!(request.params["facts"], body["params"]["facts"], "{name}");
        kinds.push(kind);
    }
    assert_eq!(
        kinds,
        legacy_card_kinds()
            .filter(|kind| *kind != CardKind::SecretUse)
            .collect::<Vec<_>>(),
        "a generic card kind was not checked"
    );
}

#[test]
fn website_and_app_cards_keep_their_authorization_fields() {
    use cerebellum_core::artifact_bytes::sha256_hex;

    // Hashes of the previously shipped requests with only presentation fields removed.
    let pins = [
        (
            CardKind::WebsiteAccessInCall,
            "6b024bb93c27c790df9983c817767fdc7b911526d6c859cf8d3d9072932c7128",
        ),
        (
            CardKind::AppControl,
            "0bc4a528edb2a131d423e2613d0fea2d3e3e08dc152f5a1cd778ec80672d98fd",
        ),
    ];
    let cards = todays_cards();
    for (kind, pin) in pins {
        let (_, name, body, deadline) = cards.iter().find(|(actual, ..)| *actual == kind).unwrap();
        let mut params = request_for(kind, body, *deadline).params.clone();
        let fields = params.as_object_mut().unwrap();
        for field in ["title", "prompt", "facts"] {
            fields.remove(field);
        }
        for option in fields.get_mut("options").unwrap().as_array_mut().unwrap() {
            let option = option.as_object_mut().unwrap();
            for field in ["label", "local_label", "detail"] {
                option.remove(field);
            }
        }
        assert_eq!(sha256_hex(params.to_string().as_bytes()), pin, "{name}");
    }
}

/// The params as the reverse elicitation lane (see `mod.rs`) sent them: the
/// builder's params with the enforced deadline stamped as `expires_in_ms`.
/// Written out here rather than taken from the mapping, so the comparison
/// below is with that earlier wire and not with the mapping's own idea of it.
fn as_the_reverse_lane_sent_it(body: &Value, deadline: Duration) -> Value {
    let mut params = body["params"].clone();
    params["expires_in_ms"] = json!(deadline.as_millis() as u64);
    params
}

/// The keys Cingulate accepts in a `consent.request` and in an option. It
/// refuses any other, so a card carrying one would be shown to nobody.
const REQUEST_KEYS: [&str; 22] = [
    "kind",
    "title",
    "prompt",
    "options",
    "default",
    "urgency",
    "on_expiry",
    "material_damage",
    "late_execution",
    "target",
    "expires_in_ms",
    "scope",
    "args_digest",
    "dedup_key",
    "duration",
    "facts",
    "preview",
    "binding",
    "session_ref",
    "parent_session_ref",
    "requester_ref",
    "single_use",
];
const OPTION_KEYS: [&str; 5] = ["id", "label", "effect", "detail", "group"];

/// Every generic card maps to a kind-`consent` request Cingulate's closed decoder
/// accepts, and differs from the card the reverse elicitation lane sent only
/// by what Cingulate's closed format requires: no `requestedSchema`, no
/// `call_key`, no option `next_step`, and the call key as `requester_ref`.
/// So every field the phone renders is unchanged.
#[test]
fn every_generic_card_kind_shows_the_phone_what_it_showed_before() {
    for (kind, name, body, deadline) in todays_cards()
        .into_iter()
        .filter(|(kind, ..)| *kind != CardKind::SecretUse)
    {
        let request = request_for(kind, &body, deadline);
        let params = request.params.as_object().unwrap();
        assert_eq!(params["kind"], wire::KIND_CONSENT, "{name}");
        for key in params.keys() {
            assert!(
                REQUEST_KEYS.contains(&key.as_str()),
                "{name}: carries {key}"
            );
        }
        for option in params["options"].as_array().unwrap() {
            for key in option.as_object().unwrap().keys() {
                assert!(
                    OPTION_KEYS.contains(&key.as_str()),
                    "{name}: option carries {key}"
                );
            }
        }
        assert_eq!(params["requester_ref"], GOLDEN_CALL_KEY, "{name}");
        assert!(
            params.get("at_console").is_none(),
            "{name}: at_console must not be sent"
        );

        let mut before = as_the_reverse_lane_sent_it(&body, deadline);
        before.as_object_mut().unwrap().remove("requestedSchema");
        for option in before["options"].as_array_mut().unwrap() {
            option.as_object_mut().unwrap().remove("next_step");
        }
        let mut after = request.params.clone();
        after.as_object_mut().unwrap().remove("requester_ref");
        assert_eq!(
            after, before,
            "{name}: the card changed beyond what Cingulate requires"
        );
        assert_eq!(
            serde_json::to_string(&phone_visible(&request.params)).unwrap(),
            serde_json::to_string(&phone_visible(&as_the_reverse_lane_sent_it(
                &body, deadline
            )))
            .unwrap(),
            "{name}: the phone-visible fields are not byte-identical"
        );
    }
}

#[test]
fn single_use_is_negotiated_only_for_login_cards_across_all_kinds() {
    for standing in [true, false] {
        for (kind, name, body, deadline) in cards_with_standing(standing) {
            for features in [
                super::features::CingulateFeatures::default(),
                super::features::CingulateFeatures {
                    option_group: true,
                    single_use: true,
                    no_expiry: false,
                    secret_use_approval: true,
                    card_picks: false,
                    card_pick_layers: false,
                    card_presence: false,
                    transient_preview_once: false,
                    option_presence: false,
                    deny_revoke_check: false,
                    answer_uptime: false,
                    card_check_setting: false,
                    permissions_sign: false,
                    option_grant: false,
                    own_cards: false,
                    history_removals: None,
                    history_given: None,
                    card_words: false,
                    withdraw_person_stopped: false,
                },
            ] {
                let card = request_for(kind, &body, deadline).for_features(features);
                let expected = features.single_use
                    && matches!(kind, CardKind::LoginCapture | CardKind::LoginImport);
                if expected {
                    assert_eq!(card.params["single_use"], true, "{name}");
                } else {
                    assert!(
                        card.params.get("single_use").is_none(),
                        "{name}: non-login or unsupported card carries single_use"
                    );
                }
            }
        }
    }
}

/// The agent's next step after an option never rides the card: the card
/// carries only the options the operator chooses between. No current builder
/// renders a next step; a body that carries one (an older or outside caller)
/// has it moved off the card and kept for cerebellum's reply.
#[test]
fn no_card_carries_a_next_step() {
    for (kind, name, body, deadline) in todays_cards() {
        let request = request_for(kind, &body, deadline);
        assert!(
            !request.params.to_string().contains("next_step"),
            "{name}: the card carries a next step"
        );
        let steps_before: Vec<(String, String)> = body["params"]["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|option| {
                Some((
                    option["id"].as_str()?.to_string(),
                    option.get("next_step")?.as_str()?.to_string(),
                ))
            })
            .collect();
        let steps_after: Vec<(String, String)> = request.next_steps.clone().into_iter().collect();
        assert_eq!(
            steps_after, steps_before,
            "{name}: next steps for the reply"
        );
    }
}

fn uses_windows_capture_golden(kind: CardKind) -> bool {
    cfg!(all(windows, windows_agent_browser_reviewed)) && kind == CardKind::LoginCapture
}

/// Each kind's request, pinned as the exact bytes sent. `SHA256SUMS` pins
/// the shared files; key-bound Windows compares to its own login capture file. Run with
/// `CEREBELLUM_WRITE_CINGULATE_CARD_GOLDENS=1` to rewrite them after a
/// deliberate change, or set it to an output directory for a read-only checkout.
#[test]
fn every_legacy_card_kind_matches_its_golden() {
    const DIR: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/cingulate-consent-cards-v1"
    );
    let output = std::env::var_os("CEREBELLUM_WRITE_CINGULATE_CARD_GOLDENS");
    let write = output.is_some();
    let dir = match output.as_deref() {
        Some(path) if path != "1" => std::path::Path::new(path),
        _ => std::path::Path::new(DIR),
    };
    if write {
        let (kind, _, body, deadline) = todays_cards_with_windows_capture(true)
            .into_iter()
            .find(|(kind, ..)| *kind == CardKind::LoginCapture)
            .unwrap();
        let request = request_for(kind, &body, deadline);
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("login-capture-windows-release.json"),
            format!(
                "{}\n",
                serde_json::to_string_pretty(&request.params).unwrap()
            ),
        )
        .unwrap();
    }
    let mut sums = String::new();
    let mut kinds = Vec::new();
    let cases = if write {
        todays_cards_with_windows_capture(false)
    } else {
        todays_cards()
    };
    for (kind, name, body, deadline) in cases {
        if kind == CardKind::UserBrowserSite {
            assert_eq!(deadline, Duration::from_secs(120));
        }
        let request = request_for(kind, &body, deadline);
        let rendered = format!(
            "{}\n",
            serde_json::to_string_pretty(&request.params).unwrap()
        );
        let golden_name = if !write && uses_windows_capture_golden(kind) {
            "login-capture-windows-release.json"
        } else {
            name
        };
        let path = dir.join(golden_name);
        if write {
            std::fs::write(&path, &rendered).unwrap();
        }
        let pinned = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{golden_name}: {error}\nrendered:\n{rendered}"));
        assert_eq!(
            pinned, rendered,
            "{golden_name}: the card changed from its golden"
        );
        let shared = if golden_name == name {
            pinned
        } else {
            std::fs::read_to_string(dir.join(name)).unwrap()
        };
        use sha2::{Digest, Sha256};
        let digest: String = Sha256::digest(shared.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        sums.push_str(&format!("{digest}  {name}\n"));
        kinds.push(kind);
    }
    assert_eq!(
        kinds,
        legacy_card_kinds().collect::<Vec<_>>(),
        "a legacy card kind has no golden"
    );
    let sums_path = dir.join("SHA256SUMS");
    if write {
        std::fs::write(&sums_path, &sums).unwrap();
    }
    assert_eq!(std::fs::read_to_string(&sums_path).unwrap(), sums);
}

#[test]
fn generic_body_rejects_at_console_even_when_null() {
    let (_, _, mut body, deadline) = todays_cards()
        .into_iter()
        .find(|(kind, ..)| *kind == CardKind::Takeover)
        .unwrap();
    assert!(GrantCardRequest::takeover(&body, deadline, None, None).is_ok());
    for value in [Value::Null, Value::from("mac-1")] {
        body["params"]["at_console"] = value;
        assert!(GrantCardRequest::takeover(&body, deadline, None, None).is_err());
    }
}

/// A call key that Cingulate would refuse as `requester_ref` is left off:
/// it is correlation only, and a refused request is a card nobody sees.
#[test]
fn an_unfit_call_key_is_left_off_the_card() {
    let (kind, _, body, deadline) = todays_cards().remove(0);
    let request =
        FixtureCard::from_body(kind, &body, deadline, Some("bad\nkey"), Some("dedup-1")).unwrap();
    assert!(request.params.get("requester_ref").is_none());
    assert_eq!(request.params["dedup_key"], "dedup-1");
}

// ---------------------------------------------------------------------------
// The desk against the scripted Cingulate
// ---------------------------------------------------------------------------

pub(super) trait RaiseFixture {
    async fn raise_fixture(&mut self, card: FixtureCard, subject: &str) -> Result<String, Ending>;
}

impl RaiseFixture for DeskSession<'_> {
    async fn raise_fixture(&mut self, card: FixtureCard, subject: &str) -> Result<String, Ending> {
        super::desk::test_support::raise_fixture(self, card, subject).await
    }
}

#[test]
fn ordinary_builders_refuse_a_grant_familys_payload() {
    let (_, _, website, deadline) = todays_cards()
        .into_iter()
        .find(|(kind, ..)| *kind == CardKind::WebsiteAccessInCall)
        .unwrap();
    assert!(
        CardRequest::login_import(&website, deadline, None, None).is_err(),
        "an ordinary login builder accepted a unified-grant website offer"
    );
}

#[test]
fn grant_builders_refuse_an_ordinary_familys_payload() {
    let (_, _, login, deadline) = todays_cards()
        .into_iter()
        .find(|(kind, ..)| *kind == CardKind::LoginImport)
        .unwrap();
    assert!(
        GrantCardRequest::website_access_in_call(&login, deadline, None, None).is_err(),
        "a unified-grant website builder accepted an ordinary login offer"
    );
}

// Wrong-family sends are compile-fail tests on GrantCardRequest. Check that
// each legacy builder supplies the correct type and local kind as well.
#[test]
fn legacy_builders_fix_their_card_kind_and_family() {
    for (kind, _, body, deadline) in todays_cards() {
        let card = request_for(kind, &body, deadline);
        assert_eq!(card.kind, kind);
        assert_eq!(
            matches!(card, FixtureCard::Grant(_)),
            kind.requires_agent_grant_store(),
            "{kind:?}"
        );
    }
}

/// Every card kind goes out as its golden request.
#[tokio::test]
async fn every_card_kind_is_raised_with_cingulate() {
    for (kind, name, body, deadline) in todays_cards() {
        let cingulate = ScriptedCingulate::new();
        cingulate.then(wire::CONSENT_REQUEST, created());
        let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
        let (live, _) = live_call("sc_head_alf");
        let request = request_for(kind, &body, deadline);
        let expected = request.params.clone();
        let mut session = desk.session(&live).await.unwrap();
        session.raise_fixture(request, name).await.unwrap();
        assert_eq!(
            cingulate.calls(),
            vec![(wire::CONSENT_REQUEST.to_string(), expected)],
            "{name}"
        );
        assert_eq!(desk.raised("el_1").unwrap().kind, kind, "{name}");
    }
}

#[tokio::test]
async fn single_use_login_answers_stay_attached_and_timeouts_detach_before_pending() {
    let create_reply: Value = serde_json::from_str(include_str!(
        "../../tests/vectors/consent-outcomes-refs-v1/single-use-reply.json"
    ))
    .unwrap();
    let capture_card = || {
        cards_with_standing(true)
            .into_iter()
            .find(|(kind, _, _, _)| *kind == CardKind::LoginCapture)
            .map(|(kind, name, body, deadline)| {
                (request_for(kind, &body, deadline).ordinary(), name)
            })
            .unwrap()
    };
    let features = Some(super::features::CingulateFeatures {
        option_group: true,
        single_use: true,
        no_expiry: false,
        secret_use_approval: true,
        card_picks: false,
        card_pick_layers: false,
        card_presence: false,
        transient_preview_once: false,
        option_presence: false,
        deny_revoke_check: false,
        answer_uptime: false,
        card_check_setting: false,
        permissions_sign: false,
        option_grant: false,
        own_cards: false,
        history_removals: None,
        history_given: None,
        card_words: false,
        withdraw_person_stopped: false,
    });

    let cingulate = ScriptedCingulate::new();
    cingulate.report_features(features);
    cingulate
        .then(
            wire::CONSENT_REQUEST,
            Reply::Result(create_reply["result"].clone()),
        )
        .then(
            wire::CONSENT_AWAIT,
            Reply::Result(json!({
                "elicitation_id": "el_1",
                "state": "answered",
                "answered_choice_id": "allow"
            })),
        );
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let (live, _) = live_call("sc_head_alf");
    let mut session = desk.session(&live).await.unwrap();
    let (request, name) = capture_card();
    let id = session.raise(request, name).await.unwrap();
    assert_eq!(cingulate.calls()[0].1["single_use"], true);
    assert_eq!(id, "el_1");
    let ending = session
        .park(&id, Duration::from_secs(600), std::future::pending())
        .await;
    assert_eq!(
        ending,
        InCall::Settled(Ending::Granted {
            choice_id: "allow".into()
        })
    );
    assert_eq!(
        cingulate.methods(),
        vec![wire::CONSENT_REQUEST, wire::CONSENT_AWAIT],
        "an answer consumed while waiting must stay attached"
    );

    let cingulate = ScriptedCingulate::new();
    cingulate.report_features(features);
    cingulate
        .then(
            wire::CONSENT_REQUEST,
            Reply::Result(create_reply["result"].clone()),
        )
        .then(wire::CONSENT_AWAIT, Reply::Result(pending()))
        .then(wire::CONSENT_DETACH, Reply::Result(detached()));
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let (live, _) = live_call("sc_head_alf");
    let mut session = desk.session(&live).await.unwrap();
    let (request, name) = capture_card();
    let id = session.raise(request, name).await.unwrap();
    assert_eq!(cingulate.calls()[0].1["single_use"], true);
    let ending = session
        .park(&id, Duration::from_secs(120), std::future::pending())
        .await;
    assert_eq!(ending, InCall::Pending { ask_id: id.clone() });
    assert_eq!(
        cingulate.methods(),
        vec![
            wire::CONSENT_REQUEST,
            wire::CONSENT_AWAIT,
            wire::CONSENT_DETACH
        ],
        "the card must detach before its call reports pending"
    );
    let reply = pending_reply(&id);
    assert_eq!(reply["outcome"], "consent_pending");
    assert_eq!(reply["ask_id"], id);
}

/// Every refusal code, named with the ending it must map to:
///
/// - `NotPutToAnyone` only where nobody can be reached and asking again
///   cannot help until something outside cerebellum changes: cerebellum is
///   not an admitted requester, the card has no safe default, the agent is
///   retired.
/// - `DeliveryFailed` where cerebellum built a card Cingulate cannot accept
///   (a defect here: retry once, then the module needs attention), and where
///   the request could not be carried.
/// - `NoAnswer` where the card is gone from this requester's view.
#[test]
fn every_refusal_code_maps_to_its_typed_ending() {
    use super::double::refusal;
    let table: [(&str, Ending); 17] = [
        // Nobody can be reached.
        ("elicitation_requester_refused", Ending::NotPutToAnyone),
        ("elicitation_fail_closed_required", Ending::NotPutToAnyone),
        ("consent_retired", Ending::NotPutToAnyone),
        ("access_no_head", Ending::NotPutToAnyone),
        // Cerebellum built a bad card.
        ("elicitation_invalid_request", Ending::DeliveryFailed),
        ("elicitation_unknown_kind", Ending::DeliveryFailed),
        ("elicitation_request_too_large", Ending::DeliveryFailed),
        ("invalid_request", Ending::DeliveryFailed),
        // The request could not be carried.
        ("unknown_method", Ending::DeliveryFailed),
        ("consent_unavailable", Ending::DeliveryFailed),
        ("access_unavailable", Ending::DeliveryFailed),
        ("elicitation_store_error", Ending::DeliveryFailed),
        ("cancelled", Ending::DeliveryFailed),
        ("elicitation_invalid_execution", Ending::DeliveryFailed),
        ("some_future_code", Ending::DeliveryFailed),
        // The card is gone from this requester's view.
        ("elicitation_not_owner", Ending::NoAnswer),
        ("elicitation_not_found", Ending::NoAnswer),
    ];
    let wrong: Vec<String> = table
        .iter()
        .filter_map(|(code, expected)| {
            let got = Ending::of_refusal(&refusal(code));
            (got != *expected).then(|| format!("{code}: expected {expected:?}, got {got:?}"))
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "mismapped refusal codes:\n{}",
        wrong.join("\n")
    );
    // Every code the client knows is in the table, so none is left to the
    // match's default by accident.
    for (code, _) in table.iter().filter(|(code, _)| *code != "some_future_code") {
        assert!(
            !matches!(
                super::wire::RefusalCode::parse(code),
                super::wire::RefusalCode::Unknown(_)
            ),
            "{code} is not a known refusal code"
        );
    }
    assert_eq!(
        Ending::of_refusal(&CallError::Transport { code: None }),
        Ending::DeliveryFailed
    );
}

/// A call that cannot get a card raised for reasons that are not about
/// Cingulate or the person ends on its own `consent_unavailable` row, never
/// as `DeliveryFailed` ("undeliverable, retry"), which would send the agent
/// retrying something no retry fixes.
#[test]
fn calls_that_cannot_raise_a_card_take_their_refusal_rows() {
    let transport = |code: &str| CallError::Transport {
        code: Some(code.into()),
    };
    for (error, expected) in [
        (CallError::NotLive, NoCard::CallEnded),
        (CallError::RegistryUnreadable, NoCard::RegistryUnreadable),
        (CallError::RegistryNewer, NoCard::RegistryNewer),
        (transport("scope_not_carrier"), NoCard::NotACarrier),
        (transport("scope_ended"), NoCard::ScopeEnded),
    ] {
        assert_eq!(
            Ending::of_refusal(&error),
            Ending::NoCard(expected),
            "{error:?}"
        );
    }
    assert_eq!(
        Ending::of_refusal(&transport("some_other_open_refusal")),
        Ending::DeliveryFailed
    );
    for (not_live, expected) in [
        (NotLive::Unscoped, NoCard::NoAgentSession),
        (NotLive::NoAgent, NoCard::NoAgentSession),
        (NotLive::CallEnded, NoCard::CallEnded),
    ] {
        assert_eq!(NoCard::of_not_live(not_live), expected, "{not_live:?}");
    }
    let rows: Vec<(Option<&str>, Option<&str>)> = [
        NoCard::NoAgentSession,
        NoCard::NotACarrier,
        NoCard::ScopeEnded,
        NoCard::RegistryUnreadable,
        NoCard::RegistryNewer,
        NoCard::CallEnded,
    ]
    .into_iter()
    .map(|row| (row.reason(), row.remedy()))
    .collect();
    assert_eq!(
        rows,
        vec![
            (
                Some("no_agent_session"),
                Some(
                    "call from the agent session that needs the permission; it can raise the card"
                )
            ),
            (
                Some("not_a_carrier"),
                Some(
                    "the agent session does not list cerebellum as a carrier; restart the session"
                )
            ),
            (
                Some("scope_ended"),
                Some("this session has ended; call from the current session")
            ),
            (
                Some("consent_registry_unreadable"),
                Some("Browser and Computer Use cannot read cingulate_raised.json, so it cannot ask for approval or read answers.")
            ),
            (
                Some("consent_registry_unreadable"),
                Some("Update Browser and Computer Use so it can read cingulate_raised.json and ask for approval again.")
            ),
            (None, None),
        ]
    );
}

/// A daemon that refuses the route to Cingulate replies with its own code,
/// and the call ends with that code's `NoCard` reason: `scope_not_carrier`
/// is `NotACarrier`, `scope_ended` is `ScopeEnded`.
#[tokio::test]
async fn a_refused_route_open_takes_its_refusal_row() {
    for (code, expected) in [
        ("scope_not_carrier", NoCard::NotACarrier),
        ("scope_ended", NoCard::ScopeEnded),
    ] {
        let cingulate = ScriptedCingulate::new();
        *cingulate.refuse_open.lock().unwrap() = Some(code);
        let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
        let (live, _) = live_call("sc_head_alf");
        let error = desk.session(&live).await.err().unwrap();
        assert_eq!(
            Ending::of_refusal(&error),
            Ending::NoCard(expected),
            "{code}"
        );
        assert!(cingulate.methods().is_empty(), "{code}");
    }
}

/// Settled records read against the card they answer: a grant option, the
/// decline, an option the card did not offer as a grant, expiry, withdrawal.
#[test]
fn settled_records_map_to_endings_against_their_card() {
    let card = RaisedCard {
        elicitation_id: "el_1".into(),
        session: live_call("sc_head_alf").0.session().clone(),
        kind: CardKind::AppControl,
        subject: "app".into(),
        grant_ids: vec!["allow_once".into()],
        decline_id: "deny".into(),
        next_steps: Default::default(),
        applied: false,
        lifecycle: Default::default(),
    };
    let with = |state: &str, choice: Option<&str>| {
        let mut record = answered();
        record["state"] = json!(state);
        match choice {
            Some(choice) => record["answered_choice_id"] = json!(choice),
            None => {
                record.as_object_mut().unwrap().remove("answered_choice_id");
            }
        }
        Ending::of_record(&Record::parse(record).unwrap(), &card)
    };
    assert_eq!(
        with("answered", Some("allow_once")),
        Some(Ending::Granted {
            choice_id: "allow_once".into()
        })
    );
    assert_eq!(
        with("answered", Some("deny")),
        Some(Ending::Declined {
            choice_id: "deny".into()
        })
    );
    assert_eq!(
        with("answered", Some("allow_always")),
        Some(Ending::Declined {
            choice_id: "allow_always".into()
        })
    );
    assert_eq!(with("expired", None), Some(Ending::NoAnswer));
    assert_eq!(with("withdrawn", None), Some(Ending::Withdrawn));
    assert_eq!(with("pending", None), None);
}

/// No route to Cingulate is opened unless a live inbound call from the
/// session is held at that moment: not for a call that has returned or whose
/// route unbound, not for an unscoped route, not for a scope with no agent.
#[tokio::test]
async fn the_route_is_never_opened_without_a_live_inbound_call() {
    let cingulate = ScriptedCingulate::new();
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));

    let (live, hold) = live_call("sc_head_alf");
    hold.close();
    assert_eq!(desk.session(&live).await.err(), Some(CallError::NotLive));
    assert_eq!(
        cingulate.opens(),
        0,
        "a route was opened for a call no longer held"
    );

    let ended = TestHold::new(false);
    assert_eq!(
        LiveCall::from_inbound(
            Some(&stamp("sc_head_alf", Some("agent-alf"))),
            ended.guard(),
            ended.clone(),
        )
        .err(),
        Some(NotLive::CallEnded)
    );
    let held = TestHold::new(true);
    assert_eq!(
        LiveCall::from_inbound(None, held.guard(), held.clone()).err(),
        Some(NotLive::Unscoped)
    );
    let no_agent = stamp("sc_head_alf", None);
    assert_eq!(
        LiveCall::from_inbound(Some(&no_agent), held.guard(), held.clone()).err(),
        Some(NotLive::NoAgent)
    );
    let mut flow = stamp("sc_flow", Some("agent-alf"));
    flow.attributes = flow.attributes.with_flow_id(Some("flow-1".into()));
    assert_eq!(
        LiveCall::from_inbound(Some(&flow), held.guard(), held.clone()).err(),
        Some(NotLive::NoAgent)
    );

    // Positive control: a held call opens exactly one route.
    let (live, _) = live_call("sc_head_alf");
    assert!(desk.session(&live).await.is_ok());
    assert_eq!(cingulate.opens(), 1);
}

/// The production hold follows the inbound call itself: it holds while the
/// request's in-flight guard is alive and its route is bound, and ends when
/// the frame loop drops the guard (the call replied) or the route unbinds.
#[tokio::test]
async fn the_production_hold_ends_with_the_inbound_call() {
    use cerebellum_core::clock::SystemClock;
    use cerebellum_core::dispatch::DispatchTimingState;

    struct Route(AtomicBool);
    impl crate::computer_grants::RouteLiveness for Route {
        fn route_open(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
        fn conversation_open(&self) -> bool {
            true
        }
    }

    let clock = SystemClock::new();
    let timing = Arc::new(DispatchTimingState::new(&clock));
    let scope = stamp("sc_head_alf", Some("agent-alf"));
    let cingulate = ScriptedCingulate::new();
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));

    // The call replied: its guard is dropped.
    let guard = Arc::new(timing.enter(&clock));
    let route = Arc::new(Route(AtomicBool::new(true)));
    let live = LiveCall::from_inbound(Some(&scope), &guard, route.clone()).unwrap();
    assert!(live.is_held());
    drop(guard);
    assert!(!live.is_held());
    assert_eq!(desk.session(&live).await.err(), Some(CallError::NotLive));

    // The call's route unbound while its guard was still alive.
    let guard = Arc::new(timing.enter(&clock));
    let live = LiveCall::from_inbound(Some(&scope), &guard, route.clone()).unwrap();
    route.0.store(false, Ordering::SeqCst);
    assert_eq!(desk.session(&live).await.err(), Some(CallError::NotLive));
    assert_eq!(
        LiveCall::from_inbound(Some(&scope), &guard, route).err(),
        Some(NotLive::CallEnded)
    );
    assert_eq!(cingulate.opens(), 0);
}

// ---------------------------------------------------------------------------
// The registry file
// ---------------------------------------------------------------------------

/// Finished cards are pruned to a bounded window when the registry is saved,
/// while a card holding an unused single-use approval, one whose execution
/// report is still owed, and an open card survive unchanged.
#[tokio::test]
async fn finished_cards_are_pruned_and_live_ones_survive() {
    use crate::cingulate_client::desk::{CardLifecycle, ExecutionReport, RaisedCard};
    let scratch = Scratch::new("prune");
    let (live, _) = live_call("sc_head_alf");
    let card = |id: &str, applied: bool, lifecycle: CardLifecycle| RaisedCard {
        elicitation_id: id.into(),
        session: live.session().clone(),
        kind: CardKind::LoginCapture,
        subject: format!("subject-{id}"),
        grant_ids: vec!["allow".into()],
        decline_id: "deny".into(),
        next_steps: Default::default(),
        applied,
        lifecycle,
    };
    let report = Some(ExecutionReport {
        execution: wire::Execution::Executed,
        reason: None,
    });
    let mut cards: Vec<_> = (0..200u64)
        .map(|n| {
            card(
                &format!("el_done_{n}"),
                true,
                CardLifecycle {
                    answered: true,
                    acked: true,
                    final_report: report,
                    reported: n % 2 == 0,
                    report_undeliverable: n % 2 == 1,
                    raised_at_ms: Some(1_000 + n),
                    ..Default::default()
                },
            )
        })
        .collect();
    let approval = card(
        "el_approval",
        true,
        CardLifecycle {
            answered: true,
            acked: true,
            approval: Some("allow".into()),
            raised_at_ms: Some(1),
            ..Default::default()
        },
    );
    let owed = card(
        "el_owed",
        true,
        CardLifecycle {
            answered: true,
            acked: true,
            final_report: report,
            raised_at_ms: Some(2),
            ..Default::default()
        },
    );
    let open = card("el_open", false, CardLifecycle::default());
    cards.extend([approval.clone(), owed.clone(), open.clone()]);
    scratch.store().save(&cards).unwrap();

    let cingulate = ScriptedCingulate::new();
    let desk = ConsentDesk::with_store(Arc::new(cingulate.clone()), Arc::new(scratch.store()));
    // Any transition saves the registry.
    desk.finish_execution("el_unknown", wire::Execution::Executed, None)
        .unwrap();
    let stored = scratch.store().load().unwrap();
    assert_eq!(stored.len(), 32 + 3, "finished cards were not pruned");
    for survivor in [&approval, &owed, &open] {
        assert!(
            stored.contains(survivor),
            "{} changed",
            survivor.elicitation_id
        );
    }
    // The newest finished cards are the ones kept.
    assert!(stored
        .iter()
        .any(|card| card.elicitation_id == "el_done_199"));
    assert!(!stored.iter().any(|card| card.elicitation_id == "el_done_0"));
    let reopened = ConsentDesk::with_store(Arc::new(cingulate.clone()), Arc::new(scratch.store()));
    assert_eq!(reopened.raised("el_approval"), Some(approval));
    assert!(reopened.raised("el_done_0").is_none());
}

/// A registry file this build cannot read (a newer version, damaged, or
/// unversioned) is never overwritten, and while it stands no route is
/// opened and no card is raised. Only a newer file calls for updating the module.
#[tokio::test]
async fn an_unreadable_registry_is_refused_and_never_overwritten() {
    for (name, bytes) in [
        ("newer", br#"{"version":5,"cards":[]}"#.to_vec()),
        ("damaged", b"{not json".to_vec()),
        ("unversioned", b"[]".to_vec()),
    ] {
        let scratch = Scratch::new(name);
        let store = scratch.store();
        let path = store.path();
        std::fs::write(path, &bytes).unwrap();
        assert!(store.load().is_err(), "{name}");
        let cingulate = ScriptedCingulate::new();
        let desk = ConsentDesk::with_store(Arc::new(cingulate.clone()), Arc::new(scratch.store()));
        let (live, _) = live_call("sc_head_alf");
        let error = desk.session(&live).await.err();
        let expected = if name == "newer" {
            CallError::RegistryNewer
        } else {
            CallError::RegistryUnreadable
        };
        assert_eq!(error, Some(expected), "{name}");
        let sentence = if name == "newer" {
            Sentence::CardsNewer
        } else {
            Sentence::CardsUnreadable
        };
        let (_, said) = desk.registry_health_message().unwrap();
        assert_eq!(said, sentence, "{name}");
        assert_eq!(cingulate.opens(), 0, "{name}: a route was opened");
        assert!(desk.mark_applied("el_1").is_err(), "{name}");
        assert_eq!(std::fs::read(path).unwrap(), bytes, "{name}: overwritten");
        assert!(!scratch.floor().exists(), "{name}: the floor was raised");
    }
}

// ---------------------------------------------------------------------------
// Subjects
// ---------------------------------------------------------------------------

/// Each kind has one subject function. Subjects of different kinds never
/// collide, even where the same conversation key is all they carry; both
/// website kinds give the same subject for the same origins in any order,
/// so a navigate joins an open `open_grant` card; and a login subject reads
/// back into its parts.
#[test]
fn every_kind_has_one_subject_and_kinds_never_collide() {
    use crate::computer_grants::LoginCapability;
    let conversation = "conv-1";
    let origins = vec![
        "https://b.example".to_string(),
        "https://a.example".to_string(),
    ];
    let reversed: Vec<String> = origins.iter().rev().cloned().collect();
    let by_kind = [
        (
            CardKind::WebsiteAccessInCall,
            subject::website_access_in_call(conversation, &origins),
        ),
        (
            CardKind::WebsiteAccessInAdvance,
            subject::website_access_in_advance(conversation, &reversed),
        ),
        (
            CardKind::AppControl,
            subject::app_control(conversation, "com.example.Editor"),
        ),
        (CardKind::Takeover, subject::takeover(conversation)),
        (
            CardKind::LoginImport,
            subject::login_import(conversation, "{\"origin\":\"https://x.com\"}"),
        ),
        (
            CardKind::LoginCapture,
            subject::login_capture(conversation, "{\"origin\":\"https://x.com\"}"),
        ),
        (
            CardKind::ProfileReidentification,
            subject::profile_reidentification(conversation),
        ),
        (
            CardKind::StuckProfileClearance,
            subject::stuck_profile_clearance("project-1", 12),
        ),
        (
            CardKind::UserBrowserSite,
            subject::user_browser_site("https://a.example"),
        ),
        (
            CardKind::SecretUse,
            subject::secret_use(conversation, "req_1"),
        ),
        (
            CardKind::AbilityTurnOn,
            subject::ability_turn_on(
                "agent-alf",
                "@cortexkit/ability-calendar",
                "sha256:test",
                false,
            ),
        ),
    ];
    assert_eq!(
        by_kind.iter().map(|(kind, _)| *kind).collect::<Vec<_>>(),
        CardKind::ALL,
        "a card kind has no subject function"
    );
    assert_eq!(
        by_kind[0].1, by_kind[1].1,
        "a navigate would not join an open open_grant card"
    );
    let distinct: std::collections::BTreeSet<&String> =
        by_kind[1..].iter().map(|(_, subject)| subject).collect();
    assert_eq!(distinct.len(), by_kind.len() - 1, "{by_kind:#?}");
    assert_ne!(
        subject::app_control(conversation, "com.a"),
        subject::app_control(conversation, "com.b")
    );
    assert_ne!(
        subject::stuck_profile_clearance("project-1", 12),
        subject::stuck_profile_clearance("project-1", 13)
    );

    let ability = "@cortexkit/ability-calendar";
    let turn_on = subject::ability_turn_on("agent-alf", ability, "sha256:reach", false);
    for changed in [
        subject::ability_turn_on("other-agent", ability, "sha256:reach", false),
        subject::ability_turn_on(
            "agent-alf",
            "@cortexkit/ability-mail",
            "sha256:reach",
            false,
        ),
        subject::ability_turn_on("agent-alf", ability, "sha256:new-reach", false),
        subject::ability_turn_on("agent-alf", ability, "sha256:reach", true),
    ] {
        assert_ne!(turn_on, changed);
    }

    let login = subject::login_parts(&by_kind[5].1).unwrap();
    assert_eq!(login.conversation_key, conversation);
    assert_eq!(login.capability, LoginCapability::CaptureLogin);
    assert_eq!(login.parameters, "{\"origin\":\"https://x.com\"}");
    assert_eq!(
        subject::login_parts(&by_kind[4].1).unwrap().capability,
        LoginCapability::ImportLogin
    );
    assert_eq!(subject::login_parts(&by_kind[3].1), None);
}

mod agent_permission_cards;
mod answer_uptime_samples;
mod card_words;
mod family_checks;
mod features;
mod no_expiry;
mod secret_use;
mod worker_options;
