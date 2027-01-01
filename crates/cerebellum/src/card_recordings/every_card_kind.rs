//! Every kind of consent card this crate sends. Each test builds its kind's
//! card with the builder production calls, turns it into the Cingulate
//! `consent.request` production sends (with the deadline the call site
//! enforces as `expires_in_ms`), and checks:
//!
//! - for the same inputs as the kind's pinned file in
//!   `tests/fixtures/cingulate-consent-cards-v1`, that the request is
//!   byte-identical to that file;
//! - for every case, the card's urgency and its `scope` (the values the
//!   resulting grant is keyed on).
//!
//! One test per kind, so the test that goes red names the kind that changed.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use cerebellum_core::artifact_bytes::sha256_hex;
use serde_json::{json, Value};

use crate::authorization::{HazardClass, Severity};
use crate::cingulate_client::card::{fixtures::FixtureCard, CardDetails, CardKind};
use crate::computer_grants::{AppIdentity, GrantNeed};
use crate::consent_card::{Urgency, LOGIN_CARD_LIFETIME};

/// The key of the agent's tool call that raised a generic card. Generic
/// pinned files carry this one as their `requester_ref`.
const GOLDEN_CALL_KEY: &str = "pf:card-golden";

/// The `consent.request` production sends to Cingulate for `body`, as
/// raised by a tool call whose key is [`GOLDEN_CALL_KEY`]. Also checks
/// that generic calls without a key omit `requester_ref`, while dedicated
/// SecretUse filings never carry one even when the call has a key.
fn as_sent(kind: CardKind, body: Value, deadline: Duration) -> CardDetails {
    let unkeyed = FixtureCard::from_body(kind, &body, deadline, None, None)
        .unwrap_or_else(|error| panic!("{kind:?}: {error:?}"));
    assert!(
        unkeyed.params.get("requester_ref").is_none(),
        "{kind:?}: a keyless card gained a key"
    );
    let keyed = FixtureCard::from_body(kind, &body, deadline, Some(GOLDEN_CALL_KEY), None)
        .unwrap_or_else(|error| panic!("{kind:?}: {error:?}"));
    if kind == CardKind::SecretUse {
        assert!(keyed.params.get("requester_ref").is_none());
    } else {
        assert_eq!(keyed.params["requester_ref"], GOLDEN_CALL_KEY);
    }
    let mut stripped = keyed.params.clone();
    stripped.as_object_mut().unwrap().remove("requester_ref");
    assert_eq!(
        stripped, unkeyed.params,
        "{kind:?}: the call key changed the rest of the card"
    );
    keyed.into_details()
}

/// The pinned Cingulate card for one kind, as the bytes on disk.
fn golden(name: &str) -> String {
    let path = std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/cingulate-consent-cards-v1"
    ))
    .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{name}: {error}"))
}

/// `params` are byte-identical to the pinned card `name`.
fn assert_golden(name: &str, params: &Value) {
    assert_eq!(
        format!("{}\n", serde_json::to_string_pretty(params).unwrap()),
        golden(name),
        "{name}: the card changed from its pinned bytes"
    );
}

/// What every card promises Cingulate: a `consent` card whose scope is a
/// nonempty object (never a digest stand-in or prose), and none of
/// `requestedSchema`, `call_key` or an option's `next_step`, which
/// Cingulate's closed request format refuses.
fn assert_cingulate_accepts(kind: &str, params: &Value) {
    assert_eq!(params["kind"], "consent", "{kind}: kind");
    assert!(
        params["scope"].as_object().is_some_and(|s| !s.is_empty()),
        "{kind}: scope is not a nonempty object: {}",
        params["scope"]
    );
    for field in ["requestedSchema", "call_key"] {
        assert!(params.get(field).is_none(), "{kind}: carries {field}");
    }
    for option in params["options"].as_array().unwrap() {
        assert!(
            option.get("next_step").is_none(),
            "{kind}: an option carries next_step"
        );
    }
}

fn assert_card(kind: &str, params: &Value, urgency: &str, scope: Value) {
    assert_cingulate_accepts(kind, params);
    assert_eq!(
        params["late_execution"], "execute",
        "{kind}: late_execution"
    );
    assert_eq!(params["urgency"], urgency, "{kind}: urgency");
    assert_eq!(params["scope"], scope, "{kind}: scope");
}

fn assert_browser_site_access_card(kind: CardKind, urgency: Urgency, wire: &str, golden: &str) {
    use crate::website_grants::BrowserGrantChoice;
    let origins = vec!["https://example.com".to_string()];
    let hazards = BTreeSet::from([HazardClass::CredentialFormSubmit]);
    for choices in [
        &[BrowserGrantChoice::SiteThirtyMinutes][..],
        &[
            BrowserGrantChoice::SiteThirtyMinutes,
            BrowserGrantChoice::OriginAlways,
        ][..],
    ] {
        let body = crate::website_grants::website_offer::requested_question(
            &origins,
            &hazards,
            Severity::new(4, true, false),
            urgency,
            choices,
        );
        let params = as_sent(kind, body, crate::management::PHONE_CONSENT_DEADLINE).params;
        assert_card(
            golden,
            &params,
            wire,
            json!({
                "origins": origins,
                "tier": 4,
                "hazards": HazardClass::ALL.map(HazardClass::as_str),
            }),
        );
        if choices.len() == 2 {
            assert_golden(golden, &params);
        }
    }
}

#[test]
fn browser_site_access_in_call_card_decodes_in_core() {
    assert_browser_site_access_card(
        CardKind::WebsiteAccessInCall,
        Urgency::High,
        "high",
        "website-access-in-call.json",
    );
}

#[test]
fn browser_site_access_in_advance_card_decodes_in_core() {
    assert_browser_site_access_card(
        CardKind::WebsiteAccessInAdvance,
        Urgency::Normal,
        "normal",
        "website-access-in-advance.json",
    );
}

#[test]
fn public_browser_site_access_cards_decode_in_core() {
    let origins = vec!["https://example.com".to_string()];
    for (kind, urgency, wire) in [
        (CardKind::WebsiteAccessInCall, Urgency::High, "high"),
        (CardKind::WebsiteAccessInAdvance, Urgency::Normal, "normal"),
    ] {
        let severity = Severity::new(2, false, false);
        let choices = crate::website_grants::offered_browser_grant_choices(
            &origins,
            &Default::default(),
            severity,
            true,
        );
        let body = crate::website_grants::website_offer::requested_question(
            &origins,
            &Default::default(),
            severity,
            urgency,
            &choices,
        );
        let params = as_sent(kind, body, crate::management::PHONE_CONSENT_DEADLINE).params;
        assert_card(
            "public sites",
            &params,
            wire,
            json!({"origins": origins, "tier": 2}),
        );
        assert!(params["options"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["id"] == "allow_all_sites_30m"));
    }
}

/// The site-access card for each option set it can offer, pinned as the
/// exact `params` the production builder renders, so the phone app can
/// check its decoder against the same bytes.
///
/// Each card is built by the production builder from the option set the
/// production offering rule picks for its case, compared with the pinned
/// file, and mapped to the Cingulate request it is raised as, which must
/// keep every option the card offers. `SHA256SUMS` beside the files pins
/// each file's hash. Run with `CEREBELLUM_WRITE_SITE_CARD_VECTORS=1` to
/// rewrite the files and the sums after a deliberate change, or set it to an
/// output directory for a read-only checkout.
#[tokio::test]
async fn browser_site_access_card_vectors_are_pinned() {
    use crate::website_grants::{offered_browser_grant_choices, BrowserGrantChoice};
    const DIR: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/browser-site-access-card-v1"
    );
    let public = vec!["https://example.com".to_string()];
    let private = vec!["http://10.0.0.5".to_string()];
    let credential = BTreeSet::from([HazardClass::CredentialFormSubmit]);
    let none = BTreeSet::new();
    let all = |choices: &[BrowserGrantChoice]| {
        choices
            .iter()
            .map(|choice| choice.option_id())
            .chain(["deny"])
            .collect::<Vec<_>>()
    };
    /// The vector's file, the card's origins and hazards, the ceiling
    /// the request needs, whether the session may be offered standing
    /// answers, and the option ids the card must carry.
    type Case<'a> = (
        &'a str,
        &'a Vec<String>,
        &'a BTreeSet<HazardClass>,
        Severity,
        bool,
        &'a [&'a str],
    );
    let cases: [Case<'_>; 5] = [
        (
            "all-options.json",
            &public,
            &none,
            Severity::new(2, false, false),
            true,
            &[
                "allow_30m",
                "allow_origin_always",
                "allow_all_sites_30m",
                "allow_all_sites_always",
                "deny",
            ],
        ),
        (
            "no-all-sites-level-4.json",
            &public,
            &none,
            Severity::new(4, false, false),
            true,
            &["allow_30m", "allow_origin_always", "deny"],
        ),
        (
            "no-all-sites-hazard.json",
            &public,
            &credential,
            Severity::new(4, true, false),
            true,
            &["allow_30m", "allow_origin_always", "deny"],
        ),
        (
            "no-all-sites-private-origin.json",
            &private,
            &none,
            Severity::new(2, false, false),
            true,
            &["allow_30m", "allow_origin_always", "deny"],
        ),
        (
            "worker-options.json",
            &public,
            &none,
            Severity::new(2, false, false),
            false,
            &["allow_30m", "allow_all_sites_30m", "deny"],
        ),
    ];
    let output = std::env::var_os("CEREBELLUM_WRITE_SITE_CARD_VECTORS");
    let write = output.is_some();
    let dir = match output.as_deref() {
        Some(path) if path != "1" => std::path::Path::new(path),
        _ => std::path::Path::new(DIR),
    };
    let mut sums = String::new();
    for (name, origins, hazards, severity, standing, expected_ids) in cases {
        let choices = if standing {
            offered_browser_grant_choices(origins, hazards, severity, true)
        } else {
            crate::permission_cards::browser_choices(
                origins,
                hazards,
                severity,
                Some(&crate::agent_grants::GrantHolder::Worker {
                    agent_id: "head".into(),
                    scope_ref: "worker".into(),
                }),
                true,
            )
        };
        assert_eq!(all(&choices), expected_ids, "{name}: offered options");
        let body = crate::website_grants::website_offer::requested_question(
            origins,
            hazards,
            severity,
            Urgency::High,
            &choices,
        );
        let params = body["params"].clone();
        let sent = as_sent(
            CardKind::WebsiteAccessInCall,
            body,
            crate::management::PHONE_CONSENT_DEADLINE,
        )
        .params;
        assert_cingulate_accepts(name, &sent);
        assert_eq!(sent["late_execution"], "execute", "{name}: late_execution");
        assert_eq!(
            sent["options"], params["options"],
            "{name}: Cingulate is offered other options than the card"
        );
        // The closed option shape permits the optional `group: "danger"` field.
        for option in params["options"].as_array().unwrap() {
            let keys: BTreeSet<&str> = option
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            assert!(
                keys.is_subset(&BTreeSet::from([
                    "id", "label", "effect", "detail", "group"
                ])),
                "{name}: option carries {keys:?}"
            );
        }
        let rendered = format!("{}\n", serde_json::to_string_pretty(&params).unwrap());
        let path = dir.join(name);
        if write {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(&path, &rendered).unwrap();
        }
        let pinned = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{name}: {error}\nrendered:\n{rendered}"));
        assert_eq!(
            pinned, rendered,
            "{name}: the card changed from the pinned vector"
        );
        let digest = sha256_hex(pinned.as_bytes());
        eprintln!("{name} sha256 {digest}");
        sums.push_str(&format!("{digest}  {name}\n"));
    }
    let sums_path = dir.join("SHA256SUMS");
    if write {
        std::fs::write(&sums_path, &sums).unwrap();
    }
    assert_eq!(
        std::fs::read_to_string(&sums_path).unwrap(),
        sums,
        "SHA256SUMS does not match the pinned vectors"
    );
}

#[tokio::test]
async fn login_import_card_decodes_in_core() {
    let presence = |transfer| crate::login_import::BrowserPresence {
        browser: "chrome".into(),
        name: "Google Chrome".into(),
        persistent_rows: 1,
        session_rows: 0,
        transfer,
        reason: None,
    };
    for (case, presence, golden) in [
        (
            "a copyable login",
            vec![presence("available")],
            Some("login-import.json"),
        ),
        ("nothing copyable", vec![presence("unsupported")], None),
    ] {
        let body = cerebellum_browser::for_tests::import_question(
            "https://x.com",
            "x.com",
            &presence,
            None,
        );
        let request = as_sent(CardKind::LoginImport, body, LOGIN_CARD_LIFETIME);
        let params = &request.params;
        assert_card(case, params, "high", json!({"origin": "https://x.com"}));
        assert_login_card_life(case, &request);
        if let Some(golden) = golden {
            assert_golden(golden, params);
        }
    }
}

#[tokio::test]
async fn login_capture_card_decodes_in_core() {
    let request = crate::login_capture::CaptureRequest {
        credential_domain: "ollama.com".into(),
        account: "work".into(),
        fetch_url: "https://ollama.com/settings".into(),
        login_url: "https://ollama.com/signin".into(),
    };
    let body = crate::login_capture::consent_question(&request);
    let card = as_sent(CardKind::LoginCapture, body, LOGIN_CARD_LIFETIME);
    let params = &card.params;
    assert_card(
        "capture_login",
        params,
        "high",
        json!({"credential_domain": "ollama.com", "account": "work"}),
    );
    assert_login_card_life("capture_login", &card);
    let golden = if cfg!(all(windows, windows_agent_browser_reviewed)) {
        "login-capture-windows-release.json"
    } else {
        "login-capture.json"
    };
    assert_golden(golden, params);
}

/// Late login approval authorizes a matching retry, with or without the
/// negotiated single-use wire flag. It never launches login work by itself.
fn assert_login_card_life(kind: &str, card: &CardDetails) {
    for single_use in [false, true] {
        let negotiated =
            card.clone()
                .for_features(crate::cingulate_client::features::CingulateFeatures {
                    option_group: true,
                    single_use,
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
        let params = &negotiated.params;
        assert_eq!(params["expires_in_ms"], 1_800_000, "{kind}: expires_in_ms");
        assert_eq!(
            params["single_use"].as_bool(),
            single_use.then_some(true),
            "{kind}: single_use"
        );
        assert_eq!(
            params["late_execution"], "execute",
            "{kind}: late_execution, single_use={single_use}"
        );
    }
}

#[tokio::test]
async fn app_control_cards_decode_in_core() {
    let need = GrantNeed::App {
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
    let apple = AppIdentity {
        team_id: None,
        designated_requirement: "anchor apple".into(),
        ad_hoc: false,
        apple_anchored: true,
    };
    let with_always: &[&'static str] = &[
        "allow_30m",
        "allow_always",
        "computer_30m",
        "computer_always",
        "deny",
    ];
    let temporary_only: &[&'static str] = &["allow_30m", "computer_30m", "deny"];
    for (case, offered, signature_changed, identity, scope) in [
        (
            "always offered",
            with_always,
            false,
            &team,
            json!({"app": "com.example.Editor", "team_id": "ABCDE12345"}),
        ),
        (
            "always not offered",
            temporary_only,
            false,
            &team,
            json!({"app": "com.example.Editor", "team_id": "ABCDE12345"}),
        ),
        (
            "signature changed",
            temporary_only,
            true,
            &team,
            json!({"app": "com.example.Editor", "team_id": "ABCDE12345"}),
        ),
        (
            "signed by Apple",
            with_always,
            false,
            &apple,
            json!({"app": "com.example.Editor", "apple_anchored": true}),
        ),
    ] {
        let body = crate::computer_grants::question_body(
            &need,
            offered,
            signature_changed,
            Some(identity),
        );
        let params = as_sent(
            CardKind::AppControl,
            body,
            crate::computer_grants::APP_QUESTION_DEADLINE,
        )
        .params;
        assert_card(case, &params, "high", scope);
        assert_eq!(params["target"]["label"], "Editor", "{case}");
        if case == "always offered" {
            assert_golden("app-control.json", &params);
        }
    }
}

#[tokio::test]
async fn takeover_card_decodes_in_core() {
    let body = crate::computer_grants::question_body(
        &GrantNeed::Takeover,
        &["allow_once", "computer_30m", "computer_always", "deny"],
        false,
        None,
    );
    let params = as_sent(
        CardKind::Takeover,
        body,
        crate::computer_grants::TAKEOVER_QUESTION_DEADLINE,
    )
    .params;
    assert_card("takeover", &params, "high", json!({"takeover": "machine"}));
    assert_golden("takeover.json", &params);
}

#[tokio::test]
async fn profile_root_rebind_card_decodes_in_core() {
    use crate::profile::{BirthTime, ManagedRootIdentity, RebindReport, RootIdentityFacts};
    let root_path = "/Users/someone/Library/Application Support/cerebellum/profiles";
    let birth_time = BirthTime {
        unix_seconds: 1_700_000_000,
        nanoseconds: 5,
    };
    let new_identity = RootIdentityFacts {
        formula: 2,
        path: root_path.into(),
        inode: 42,
        birth_time,
    };
    for (case, old_identity, old_scope) in [
        (
            "hash-only identity",
            ManagedRootIdentity::HashOnly("a1b2c3".into()),
            json!({"digest": "a1b2c3"}),
        ),
        (
            "fact identity",
            ManagedRootIdentity::Facts(RootIdentityFacts {
                inode: 41,
                ..new_identity.clone()
            }),
            json!({"formula": 2, "inode": 41, "birth_time": birth_time}),
        ),
    ] {
        let preview = RebindReport {
            old_identity,
            new_identity: new_identity.clone(),
            generation_before: 7,
            generation_after: 8,
            record_count: 3,
        };
        let body = cerebellum_browser::for_tests::rebind_question(root_path, &preview);
        let params = as_sent(
            CardKind::ProfileReidentification,
            body,
            crate::management::PHONE_CONSENT_DEADLINE,
        )
        .params;
        assert_card(
            case,
            &params,
            "normal",
            json!({
                "old_identity": old_scope,
                "new_identity": {"formula": 2, "inode": 42, "birth_time": birth_time},
                "generation": 7,
            }),
        );
        assert!(
            !params["scope"].to_string().contains("/Users"),
            "{case}: the scope names a filesystem path"
        );
        if case == "hash-only identity" {
            assert_golden("profile-reidentification.json", &params);
        }
    }
}

#[tokio::test]
async fn stuck_profile_clear_card_decodes_in_core() {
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
    let body = crate::profile::managed::launch_recovery_clear_question(&preview);
    let params = as_sent(
        CardKind::StuckProfileClearance,
        body,
        crate::management::PHONE_CONSENT_DEADLINE,
    )
    .params;
    assert_golden("stuck-profile-clearance.json", &params);
    assert_card(
        "stuck-profile clear",
        &params,
        "normal",
        json!({"profile_uuid": "7f0c2a8e-0000-4000-8000-000000000001", "sequence": 12}),
    );
}

#[tokio::test]
async fn user_browser_site_card_decodes_in_core() {
    use crate::website_grants::BrowserGrantChoice;
    let body = cerebellum_chrome::for_tests::policy::requested_site_question(
        "https://example.net",
        3,
        &BTreeSet::from([HazardClass::CredentialFormSubmit]),
        &[
            BrowserGrantChoice::SiteThirtyMinutes,
            BrowserGrantChoice::OriginAlways,
        ],
    );
    let params = as_sent(
        CardKind::UserBrowserSite,
        body,
        cerebellum_chrome::for_tests::policy::CONSENT_DEADLINE,
    )
    .params;
    assert_cingulate_accepts("user-browser site", &params);
    assert_eq!(params["late_execution"], "execute");
    assert_golden("user-browser-site.json", &params);
}

/// The vault's approval card carries the vault's request id and statement
/// unchanged and nothing else the caller chose.
#[test]
fn secret_use_card_carries_only_the_vault_request() {
    use sha2::{Digest, Sha256};
    let source = include_bytes!("../../tests/vectors/secret-use-v1/secret-approval-v1.json");
    assert_eq!(
        format!("{:x}", Sha256::digest(source)),
        "efd4ba60641586e143bce81087e4f9f5aaf8a99ffede74190303da7d4495cc27"
    );
    let vector: Value = serde_json::from_slice(source).unwrap();
    let statement = &vector["vectors"][0]["statements"][0];
    let approval = crate::browser::fill::Approval {
        request_id: statement["request_id"].as_str().unwrap().into(),
        statement_b64url: statement["statement_b64url"].as_str().unwrap().into(),
        expires_at_ms: 0,
    };
    let params = as_sent(
        CardKind::SecretUse,
        crate::login_fill_consent::secret_use_card(&approval),
        LOGIN_CARD_LIFETIME,
    )
    .params;
    assert_eq!(
        serde_json::to_vec(&params).unwrap(),
        include_bytes!("../../tests/vectors/secret-use-v1/consent.request.secret_use.json")
    );
    assert_golden("secret-use.json", &params);
}
