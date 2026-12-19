//! Each generic card family's builder refuses a payload that belongs to
//! another family or is malformed, and the call then sends nothing.
//!
//! Every refused body is first shown to pass the shared consent mapper on its
//! own (`FixtureCard::from_wire_vector`, which skips the family checks). The
//! refusal can therefore only come from that family's own check, so loosening
//! or removing the check turns these tests red.

use super::*;

/// Today's production body and deadline for `kind`.
fn today(kind: CardKind) -> (Value, Duration) {
    let (_, _, body, deadline) = todays_cards()
        .into_iter()
        .find(|(card, ..)| *card == kind)
        .unwrap();
    (body, deadline)
}

/// A copy of `base` with `edit` applied to its `params`.
fn edited(base: &Value, edit: impl FnOnce(&mut Value)) -> Value {
    let mut body = base.clone();
    edit(&mut body["params"]);
    body
}

/// Give the option `from` the id `to`, and move the default with it.
fn rename_option(params: &mut Value, from: &str, to: &str) {
    let option = params["options"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|option| option["id"] == from)
        .unwrap_or_else(|| panic!("the card has no option {from}"));
    option["id"] = json!(to);
    if params["default"] == from {
        params["default"] = json!(to);
    }
}

/// Add a copy of the option `from` under the id `to`, keeping `from`.
fn add_option(params: &mut Value, from: &str, to: &str) {
    let options = params["options"].as_array_mut().unwrap();
    let mut option = options
        .iter()
        .find(|option| option["id"] == from)
        .unwrap_or_else(|| panic!("the card has no option {from}"))
        .clone();
    option["id"] = json!(to);
    options.push(option);
}

fn drop_scope_key(params: &mut Value, key: &str) {
    assert!(
        params["scope"]
            .as_object_mut()
            .unwrap()
            .remove(key)
            .is_some(),
        "the scope has no {key}"
    );
}

/// The body of every other generic family, which `kind`'s builder must
/// refuse. The two website kinds share one payload family, and the secret-use
/// filing is not a generic consent card at all.
fn foreign_bodies(kind: CardKind) -> Vec<(String, Value)> {
    let twins = [
        CardKind::WebsiteAccessInCall,
        CardKind::WebsiteAccessInAdvance,
    ];
    todays_cards()
        .into_iter()
        .filter(|(other, ..)| {
            *other != kind
                && *other != CardKind::SecretUse
                && !(twins.contains(other) && twins.contains(&kind))
        })
        .map(|(other, name, body, _)| (format!("{other:?} body ({name})"), body))
        .collect()
}

/// Check that `kind`'s builder accepts `base`, then refuses each case and
/// every other family's body. Each refusal is followed the way production
/// callers follow it: the call ends `DeliveryFailed` before any raise, so
/// Cingulate sees no `consent.request`.
async fn refuses(kind: CardKind, base: &Value, deadline: Duration, cases: Vec<(&str, Value)>) {
    FixtureCard::from_body(kind, base, deadline, None, None)
        .unwrap_or_else(|error| panic!("{kind:?}: today's body was refused: {error:?}"));
    let cases = cases
        .into_iter()
        .map(|(case, body)| (case.to_string(), body))
        .chain(foreign_bodies(kind));
    for (case, body) in cases {
        assert!(
            FixtureCard::from_wire_vector(kind, &body, deadline, None, None).is_ok(),
            "{kind:?} {case}: the shared mapper refuses it, so it does not test the family check"
        );
        let cingulate = ScriptedCingulate::new();
        // Scripted so that a card wrongly accepted is sent and recorded,
        // rather than stopping the test on an unscripted call.
        cingulate.then(wire::CONSENT_REQUEST, created());
        let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
        let (live, _) = live_call("sc_head_alf");
        let mut session = desk.session(&live).await.unwrap();
        let raised = match FixtureCard::from_body(kind, &body, deadline, Some("tool-call-42"), None)
        {
            Ok(card) => session.raise_fixture(card, "subject").await,
            Err(_) => Err(Ending::DeliveryFailed),
        };
        assert_eq!(raised, Err(Ending::DeliveryFailed), "{kind:?} {case}");
        assert!(
            cingulate.calls().is_empty(),
            "{kind:?} {case}: a refused card reached Cingulate"
        );
    }
}

#[tokio::test]
async fn website_builders_refuse_foreign_and_malformed_payloads() {
    for kind in [
        CardKind::WebsiteAccessInCall,
        CardKind::WebsiteAccessInAdvance,
    ] {
        let (base, deadline) = today(kind);
        let cases = vec![
            (
                "app target",
                edited(&base, |p| p["target"]["kind"] = json!("app")),
            ),
            ("missing tier", edited(&base, |p| drop_scope_key(p, "tier"))),
            (
                "tier not an integer",
                edited(&base, |p| p["scope"]["tier"] = json!("4")),
            ),
            (
                "no origins",
                edited(&base, |p| p["scope"]["origins"] = json!([])),
            ),
            (
                "hazards not strings",
                edited(&base, |p| p["scope"]["hazards"] = json!([1])),
            ),
            (
                "the person's own browser",
                edited(&base, |p| p["scope"]["browser"] = json!("user")),
            ),
            (
                "computer option",
                edited(&base, |p| rename_option(p, "allow_30m", "allow_once")),
            ),
            (
                "decline is not deny",
                edited(&base, |p| rename_option(p, "deny", "keep")),
            ),
        ];
        refuses(kind, &base, deadline, cases).await;
    }
}

#[tokio::test]
async fn app_control_refuses_foreign_and_malformed_payloads() {
    let (base, deadline) = today(CardKind::AppControl);
    let cases = vec![
        (
            "site target",
            edited(&base, |p| p["target"]["kind"] = json!("site")),
        ),
        (
            "machine target",
            edited(&base, |p| p["target"]["kind"] = json!("machine")),
        ),
        ("missing app", edited(&base, |p| drop_scope_key(p, "app"))),
        (
            "empty app",
            edited(&base, |p| p["scope"]["app"] = json!("")),
        ),
        (
            "empty team id",
            edited(&base, |p| p["scope"]["team_id"] = json!("")),
        ),
        (
            "apple_anchored not a bool",
            edited(&base, |p| p["scope"]["apple_anchored"] = json!("yes")),
        ),
        (
            "takeover scope key",
            edited(&base, |p| p["scope"]["takeover"] = json!("mouse")),
        ),
        (
            "legacy app_30m option",
            edited(&base, |p| rename_option(p, "allow_30m", "app_30m")),
        ),
        (
            "legacy app_always option",
            edited(&base, |p| rename_option(p, "allow_always", "app_always")),
        ),
        (
            "website option",
            edited(&base, |p| {
                rename_option(p, "allow_30m", "allow_origin_always")
            }),
        ),
        (
            "decline is not deny",
            edited(&base, |p| rename_option(p, "deny", "keep")),
        ),
        (
            "running-app option on an app card",
            edited(&base, |p| add_option(p, "allow_30m", "allow_running_app")),
        ),
    ];
    refuses(CardKind::AppControl, &base, deadline, cases).await;
}

/// A process card, rendered by the producer, offers `allow_running_app` as
/// its only grant, and the app builder accepts it.
#[test]
fn app_control_accepts_a_process_card() {
    use crate::computer_grants::{question_body, GrantNeed, NoIdentityReader};
    let need = GrantNeed::App {
        bundle_identity: "com.example.Editor".into(),
        display_name: "Editor".into(),
        code: Arc::new(NoIdentityReader),
    };
    let body = question_body(&need, &["allow_running_app", "deny"], false, None);
    let (_, deadline) = today(CardKind::AppControl);
    let card = FixtureCard::from_body(CardKind::AppControl, &body, deadline, None, None)
        .unwrap_or_else(|error| panic!("the process card was refused: {error:?}"));
    assert_eq!(card.grant_ids, ["allow_running_app"]);
}

#[tokio::test]
async fn takeover_refuses_foreign_and_malformed_payloads() {
    let (base, deadline) = today(CardKind::Takeover);
    // The timed variant takes over the mouse in one app for a set time.
    let timed = edited(&base, |p| {
        p["target"] = json!({"kind": "app", "label": "Editor"});
        p["scope"] = json!({
            "app": "com.example.Editor",
            "takeover": "mouse",
            "duration_ms": 1_800_000,
        });
    });
    FixtureCard::from_body(CardKind::Takeover, &timed, deadline, None, None).unwrap();
    let cases = vec![
        (
            "app target on a whole-machine scope",
            edited(&base, |p| p["target"]["kind"] = json!("app")),
        ),
        (
            "site target",
            edited(&base, |p| p["target"]["kind"] = json!("site")),
        ),
        (
            "missing takeover",
            edited(&base, |p| drop_scope_key(p, "takeover")),
        ),
        (
            "mouse takeover on a machine target",
            edited(&base, |p| p["scope"]["takeover"] = json!("mouse")),
        ),
        (
            "app option allow_30m",
            edited(&base, |p| rename_option(p, "allow_once", "allow_30m")),
        ),
        (
            "app option allow_always",
            edited(&base, |p| rename_option(p, "allow_once", "allow_always")),
        ),
        (
            "running-app option",
            edited(&base, |p| {
                rename_option(p, "allow_once", "allow_running_app")
            }),
        ),
        (
            "decline is not deny",
            edited(&base, |p| rename_option(p, "deny", "keep")),
        ),
        (
            "timed without a duration",
            edited(&timed, |p| drop_scope_key(p, "duration_ms")),
        ),
        (
            "timed duration not an integer",
            edited(&timed, |p| p["scope"]["duration_ms"] = json!("30m")),
        ),
        (
            "timed with an empty app",
            edited(&timed, |p| p["scope"]["app"] = json!("")),
        ),
        (
            "timed whole-machine takeover",
            edited(&timed, |p| p["scope"]["takeover"] = json!("machine")),
        ),
        (
            "timed on a machine target",
            edited(&timed, |p| p["target"]["kind"] = json!("machine")),
        ),
    ];
    refuses(CardKind::Takeover, &base, deadline, cases).await;
}

#[tokio::test]
async fn user_browser_site_refuses_foreign_and_malformed_payloads() {
    let (base, deadline) = today(CardKind::UserBrowserSite);
    let cases = vec![
        (
            "app target",
            edited(&base, |p| p["target"]["kind"] = json!("app")),
        ),
        (
            "not the person's browser",
            edited(&base, |p| p["scope"]["browser"] = json!("agent")),
        ),
        (
            "missing hazards",
            edited(&base, |p| drop_scope_key(p, "hazards")),
        ),
        (
            "missing severity tier",
            edited(&base, |p| drop_scope_key(p, "severity_tier")),
        ),
        (
            "severity tier not an integer",
            edited(&base, |p| p["scope"]["severity_tier"] = json!("3")),
        ),
        (
            "hazards not strings",
            edited(&base, |p| p["scope"]["hazards"] = json!([1])),
        ),
        (
            "website tier key",
            edited(&base, |p| {
                drop_scope_key(p, "severity_tier");
                p["scope"]["tier"] = json!(3);
            }),
        ),
        (
            "no origins",
            edited(&base, |p| p["scope"]["origins"] = json!([])),
        ),
        (
            "computer option",
            edited(&base, |p| rename_option(p, "allow_30m", "computer_30m")),
        ),
        (
            "decline is not deny",
            edited(&base, |p| rename_option(p, "deny", "keep")),
        ),
    ];
    refuses(CardKind::UserBrowserSite, &base, deadline, cases).await;
}

#[tokio::test]
async fn login_import_refuses_foreign_and_malformed_payloads() {
    let (base, deadline) = today(CardKind::LoginImport);
    let cases = vec![
        (
            "machine target",
            edited(&base, |p| p["target"]["kind"] = json!("machine")),
        ),
        (
            "missing origin",
            edited(&base, |p| drop_scope_key(p, "origin")),
        ),
        (
            "empty origin",
            edited(&base, |p| p["scope"]["origin"] = json!("")),
        ),
        (
            "transfer from no browser",
            edited(&base, |p| rename_option(p, "transfer:chrome", "transfer:")),
        ),
        (
            "website option",
            edited(&base, |p| rename_option(p, "hand_off", "allow_30m")),
        ),
        (
            "decline is not deny",
            edited(&base, |p| rename_option(p, "deny", "keep")),
        ),
    ];
    refuses(CardKind::LoginImport, &base, deadline, cases).await;
}

#[tokio::test]
async fn login_capture_refuses_foreign_and_malformed_payloads() {
    let (base, deadline) = today(CardKind::LoginCapture);
    let cases = vec![
        (
            "machine target",
            edited(&base, |p| p["target"]["kind"] = json!("machine")),
        ),
        (
            "missing account",
            edited(&base, |p| drop_scope_key(p, "account")),
        ),
        (
            "empty account",
            edited(&base, |p| p["scope"]["account"] = json!("")),
        ),
        (
            "empty credential domain",
            edited(&base, |p| p["scope"]["credential_domain"] = json!("")),
        ),
        (
            "import origin key",
            edited(&base, |p| {
                p["scope"]["origin"] = json!("https://ollama.com")
            }),
        ),
        (
            "import option",
            edited(&base, |p| rename_option(p, "allow", "hand_off")),
        ),
        (
            "decline is not deny",
            edited(&base, |p| rename_option(p, "deny", "keep")),
        ),
    ];
    refuses(CardKind::LoginCapture, &base, deadline, cases).await;
}

#[tokio::test]
async fn profile_reidentification_refuses_foreign_and_malformed_payloads() {
    let (base, deadline) = today(CardKind::ProfileReidentification);
    let cases = vec![
        (
            "site target",
            edited(&base, |p| p["target"]["kind"] = json!("site")),
        ),
        (
            "old identity not an object",
            edited(&base, |p| p["scope"]["old_identity"] = json!("a1b2c3")),
        ),
        (
            "missing new identity",
            edited(&base, |p| drop_scope_key(p, "new_identity")),
        ),
        (
            "new identity not an object",
            edited(&base, |p| p["scope"]["new_identity"] = json!("d4e5f6")),
        ),
        (
            "missing generation",
            edited(&base, |p| drop_scope_key(p, "generation")),
        ),
        (
            "negative generation",
            edited(&base, |p| p["scope"]["generation"] = json!(-1)),
        ),
        (
            "clearance option",
            edited(&base, |p| rename_option(p, "allow", "clear")),
        ),
        (
            "decline is not deny",
            edited(&base, |p| rename_option(p, "deny", "keep")),
        ),
    ];
    refuses(CardKind::ProfileReidentification, &base, deadline, cases).await;
}

#[tokio::test]
async fn stuck_profile_clearance_refuses_foreign_and_malformed_payloads() {
    let (base, deadline) = today(CardKind::StuckProfileClearance);
    let cases = vec![
        (
            "site target",
            edited(&base, |p| p["target"]["kind"] = json!("site")),
        ),
        (
            "empty profile uuid",
            edited(&base, |p| p["scope"]["profile_uuid"] = json!("")),
        ),
        (
            "missing sequence",
            edited(&base, |p| drop_scope_key(p, "sequence")),
        ),
        (
            "sequence not an integer",
            edited(&base, |p| p["scope"]["sequence"] = json!("12")),
        ),
        (
            "reidentification option",
            edited(&base, |p| rename_option(p, "clear", "allow")),
        ),
        (
            "decline is not keep",
            edited(&base, |p| rename_option(p, "keep", "deny")),
        ),
    ];
    refuses(CardKind::StuckProfileClearance, &base, deadline, cases).await;
}

/// The takeover builder's list is exactly what a head's takeover card offers,
/// so it can neither refuse a producer's card nor admit a grant no producer
/// sends. Narrower holders get a subset, which `offered_choices` checks.
#[test]
fn takeover_grant_choices_are_exactly_the_head_card_grants() {
    let (body, deadline) = today(CardKind::Takeover);
    let card = FixtureCard::from_body(CardKind::Takeover, &body, deadline, None, None).unwrap();
    assert_eq!(
        card.grant_ids,
        crate::cingulate_client::card::TAKEOVER_GRANT_CHOICES
    );
}
