mod messages;
mod paired_recordings;

use super::grant::FIRST_CALENDAR as SUMMARY;
use super::*;
use crate::call_context::CALL_DEADLINE;
use crate::management_dispatch::handle_management_request;
use crate::test_support::cause_samples::{self, without_causes};
use sha2::{Digest, Sha256};
use std::path::Path;
use tokio::time::Instant;

const CHANNEL: u16 = 19;
const EPOCH: u32 = 1;
const CORR: u64 = 7;

/// The refusals of this set that also say as facts what went wrong, and how they are named
/// in the set of those.
const WITH_CAUSES: [(&str, &str); 19] = [
    ("ability_changed", "grant.ability_changed"),
    ("ability_grants_unavailable", "list.permissions_unreadable"),
    ("ability_not_installed", "get.ability_not_installed"),
    ("ability_nothing_to_pick", "choices.nothing_to_pick"),
    ("ability_setup_declined", "choices.setup_declined"),
    (
        "ability_store_unavailable.setup_needed",
        "choices.setup_needed_on_a_phone",
    ),
    (
        "ability_store_unavailable.source_missing",
        "choices.source_missing",
    ),
    ("ability_unknown", "get.ability_unknown"),
    ("cancelled", "grant.cancelled"),
    ("deadline_too_short", "grant.deadline_too_short"),
    ("no_channel", "grant.no_channel"),
    ("not_confirmed", "grant.not_confirmed"),
    ("not_permitted", "grant.not_permitted"),
    (
        "operator_confirmation_declined",
        "grant.operator_confirmation_declined",
    ),
    ("presence_unavailable", "grant.presence_unavailable"),
    ("route_closed", "grant.route_closed"),
    ("summary_invalid", "grant.summary_invalid"),
    ("timeout", "grant.check_timeout"),
    ("unsupported", "grant.unsupported"),
];

fn vector(name: &str) -> Vec<u8> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/ability-access-v1");
    let name = format!("management/{name}.json");
    let bytes = fs::read(dir.join(&name)).unwrap_or_else(|error| panic!("{name}: {error}"));
    let checksum = format!("{:x}  {name}", Sha256::digest(&bytes));
    assert!(
        fs::read_to_string(dir.join("SHA256SUMS"))
            .unwrap()
            .lines()
            .any(|line| line == checksum),
        "{name} does not match SHA256SUMS"
    );
    // The files end in a newline for editors; it is not part of the frame body.
    bytes.strip_suffix(b"\n").expect("vector newline").to_vec()
}

fn request_vector(name: &str) -> Frame {
    Frame::build(
        FrameType::Request,
        crate::control_flags(),
        CHANNEL,
        EPOCH,
        CORR,
        vector(&format!("{name}.request")),
    )
    .unwrap()
}

async fn start(f: &Fixture, writer: &mpsc::Sender<Frame>, name: &str) {
    crate::handle_frame(request_vector(name), writer, &f.planes)
        .await
        .unwrap();
}

async fn expect_reply(outgoing: &mut mpsc::Receiver<Frame>, name: &str, ty: FrameType) -> Value {
    expect_reply_with_desktop_summary(outgoing, name, ty, None).await
}

async fn expect_reply_with_desktop_summary(
    outgoing: &mut mpsc::Receiver<Frame>,
    name: &str,
    ty: FrameType,
    summary: Option<&str>,
) -> Value {
    let reply = grant::recv(outgoing).await;
    assert_eq!(
        (
            reply.header.ty,
            reply.header.channel,
            reply.header.epoch,
            reply.header.corr
        ),
        (ty, CHANNEL, EPOCH, CORR),
        "{name}: {}",
        String::from_utf8_lossy(&reply.body)
    );
    let mut sent = String::from_utf8(reply.body.clone()).unwrap();
    let mut body = serde_json::from_slice(&reply.body).unwrap();
    if let Some((_, named)) = WITH_CAUSES.iter().find(|(known, _)| *known == name) {
        // This set is from before the causes. They are the only thing that came since.
        cause_samples::sample(&format!("ability_access.{named}"), ty, &body);
        body = without_causes(body);
        sent = body.to_string();
    }
    if let Some(expected) = summary {
        sent = without_desktop_mail_summary(&sent, &body, expected);
    }
    let expected = vector(&format!("{name}.reply"));
    assert_eq!(sent, std::str::from_utf8(&expected).unwrap(), "{name}");
    assert!(outgoing.try_recv().is_err(), "{name}: unexpected frame");
    body
}

async fn sample(f: &Fixture, request: &str, reply: &str) -> Value {
    let (writer, mut outgoing) = mpsc::channel(8);
    start(f, &writer, request).await;
    expect_reply(&mut outgoing, reply, FrameType::Response).await
}

async fn desktop_list_sample(f: &Fixture, reply: &str) -> Value {
    let (writer, mut outgoing) = mpsc::channel(8);
    start(f, &writer, "list").await;
    expect_reply_with_desktop_summary(&mut outgoing, reply, FrameType::Response, Some("none")).await
}

fn assert_listed_picks(reply: Value) {
    let result = &reply["result"];
    let sections = result["sections"].as_array().unwrap();
    for (key, ids) in result["picks"].as_object().unwrap() {
        let section = sections
            .iter()
            .find(|section| section["key"] == *key)
            .unwrap();
        let options = section["options"].as_array().unwrap();
        let ids = ids.as_array().unwrap();
        assert!(!ids.is_empty(), "{key}: empty picked section");
        for id in ids {
            assert!(
                options.iter().any(|option| option["id"] == *id),
                "{key}: {id} not offered"
            );
        }
    }
}

#[tokio::test]
async fn settings_lifecycle_matches_the_wire_samples() {
    let f = Fixture::new();
    sample(&f, "get", "get.none").await;
    sample(&f, "choices", "choices.ungranted").await;

    let (writer, mut outgoing) = mpsc::channel(8);
    start(&f, &writer, "grant").await;
    let corr = grant::confirmation(&mut outgoing, SUMMARY).await;
    grant::allow(&f, corr);
    expect_reply(&mut outgoing, "grant", FrameType::Response).await;
    sample(&f, "get", "get.granted").await;
    desktop_list_sample(&f, "list.granted").await;
    assert_listed_picks(sample(&f, "choices", "choices.granted").await);

    // The grant still covers, but its only picked calendar is no longer listed.
    f.choices
        .lock()
        .unwrap()
        .retain(|choice| choice.id != "live");
    sample(&f, "get", "get.granted").await;
    assert_listed_picks(sample(&f, "choices", "choices.calendar-disappeared").await);

    sample(&f, "revoke", "revoke").await;
    sample(&f, "get", "get.none").await;
    desktop_list_sample(&f, "list.none").await;
    assert_eq!(
        f.planes.calls.events.drain_queued_access_changes(),
        [
            json!({"agent_id":AGENT,"ability":ABILITY,"state":"granted"}),
            json!({"agent_id":AGENT,"ability":ABILITY,"state":"none"}),
        ]
    );
}

#[tokio::test]
async fn a_non_covering_row_matches_the_ungranted_samples() {
    let f = Fixture::new();
    f.seed(false, &["live"]);
    desktop_list_sample(&f, "list.none").await;
    sample(&f, "get", "get.none").await;
    sample(&f, "choices", "choices.ungranted").await;
}

#[tokio::test]
async fn parameter_and_pick_refusals_match_the_wire_samples() {
    let f = Fixture::new();
    for name in [
        "unknown_field",
        "missing_field",
        "wrong_type",
        "invalid_value",
    ] {
        sample(&f, name, name).await;
    }
    assert_eq!(f.store().load_count(), 0);

    for name in ["not_offered", "no_picks", "ability_changed"] {
        sample(&f, name, name).await;
    }
    *f.choices.lock().unwrap() = (0..501)
        .map(|id| ScopeChoice {
            id: format!("source-{id}"),
            label: format!("Calendar {id}"),
            account: None,
            kind: None,
            detail: None,
        })
        .collect();
    sample(&f, "too_many_picks", "too_many_picks").await;
    grant::assert_no_effect(&f, ABILITY);
}

#[tokio::test]
async fn authority_store_and_resolution_refusals_match_the_wire_samples() {
    let f = Fixture::new();
    f.planes
        .routes
        .insert(CHANNEL, EPOCH, facts(Principal::Direct));
    sample(&f, "get", "operator_authority_required").await;
    assert_eq!(f.store().load_count(), 0);

    f.planes.routes.insert(CHANNEL, EPOCH, desktop());
    sample(&f, "missing_ability", "ability_unknown").await;
    f.seed_named(UNKNOWN, true, &["live"]);
    sample(&f, "missing_ability", "ability_unknown").await;
    assert!(f.store().snapshot(AGENT, UNKNOWN).unwrap().row.is_some());

    let home = crate::ability_tests::catalog::service_fixture::Home::new();
    let removed = Fixture::after_uninstall(&home).await;
    sample(&removed, "missing_ability", "ability_not_installed").await;
    assert!(removed
        .store()
        .snapshot(AGENT, UNKNOWN)
        .unwrap()
        .row
        .is_none());

    f.set_bytes(b"not JSON");
    sample(&f, "list", "ability_grants_unavailable").await;

    let (writer, mut outgoing) = mpsc::channel(8);
    start(&f, &writer, "retired_method").await;
    expect_reply(&mut outgoing, "unknown_method", FrameType::Error).await;
}

#[tokio::test]
async fn choices_source_refusals_match_the_wire_samples() {
    let f = Fixture::new();
    f.choices.lock().unwrap().clear();
    sample(&f, "choices", "ability_nothing_to_pick").await;

    let mut f = Fixture::new();
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .abilities
        .abilities =
        crate::ability_tests::readers::for_readers::for_access_setup_tests(true).into();
    sample(&f, "choices", "ability_store_unavailable.source_missing").await;

    let mut f = Fixture::new();
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .abilities
        .abilities =
        crate::ability_tests::readers::for_readers::for_access_setup_tests(false).into();
    f.planes
        .routes
        .insert(CHANNEL, EPOCH, paired(PairedDevice::ProductionPhone));
    sample(&f, "choices", "ability_store_unavailable.setup_needed").await;

    f.planes.routes.insert(CHANNEL, EPOCH, desktop());
    sample(&f, "choices", "ability_setup_declined").await;
}

#[tokio::test]
async fn daemon_confirmation_refusals_match_the_wire_samples() {
    for (name, code, detail) in [
        (
            "operator_confirmation_declined",
            "operator_declined",
            json!({}),
        ),
        (
            "presence_unavailable",
            "operator_presence_unavailable",
            json!({}),
        ),
        ("unsupported", "unsupported_control_frame", json!({})),
        ("not_permitted", "operator_request_not_permitted", json!({})),
        (
            "cancelled",
            "operator_declined",
            json!({"reason":"caller_cancelled"}),
        ),
        ("summary_invalid", "operator_summary_invalid", json!({})),
        ("not_confirmed", "", Value::Null),
    ] {
        let f = Fixture::new();
        let (writer, mut outgoing) = mpsc::channel(8);
        start(&f, &writer, "grant").await;
        let corr = grant::confirmation(&mut outgoing, SUMMARY).await;
        let (ty, body) = if code.is_empty() {
            (
                FrameType::Response,
                json!({"op":"operator.confirm","outcome":"other"}),
            )
        } else {
            (
                FrameType::Error,
                json!({"code":code,"message":"refused","detail":detail}),
            )
        };
        grant::check_reply(&f, corr, ty, body);
        expect_reply(&mut outgoing, name, FrameType::Response).await;
        grant::assert_no_effect(&f, ABILITY);
    }
}

#[tokio::test]
async fn timeout_and_management_cancel_match_the_wire_samples() {
    for timeout in [true, false] {
        let f = Fixture::new();
        let (writer, mut outgoing) = mpsc::channel(8);
        start(&f, &writer, "grant").await;
        let corr = grant::confirmation(&mut outgoing, SUMMARY).await;
        let name = if timeout {
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(290)).await;
            tokio::time::resume();
            "timeout"
        } else {
            let cancel = Frame::build(
                FrameType::Cancel,
                crate::control_flags(),
                CHANNEL,
                EPOCH,
                CORR,
                Vec::new(),
            )
            .unwrap();
            crate::handle_frame(cancel, &writer, &f.planes)
                .await
                .unwrap();
            "request_cancelled"
        };
        let withdrawal = grant::recv(&mut outgoing).await;
        assert_eq!(
            (
                withdrawal.header.ty,
                withdrawal.header.channel,
                withdrawal.header.epoch,
                withdrawal.header.corr
            ),
            (FrameType::Cancel, 0, 0, corr)
        );
        expect_reply(&mut outgoing, name, FrameType::Response).await;
        grant::assert_no_effect(&f, ABILITY);
    }
}

#[tokio::test]
async fn local_confirmation_refusals_match_the_dispatcher_samples() {
    for (name, budget) in [
        ("no_channel", None),
        ("deadline_too_short", Some(280)),
        ("route_closed", Some(300)),
    ] {
        let f = Fixture::new();
        let (writer, mut outgoing) = mpsc::channel(8);
        let request = request_vector("grant");
        let facts = desktop();
        let dispatch = handle_management_request(request.clone(), &writer, &facts, &f.planes);
        // Supply the admitted facts directly: the wire entry point always sets a
        // terminal and a full grant budget, and drops requests on closed routes.
        if let Some(budget) = budget {
            if name == "route_closed" {
                f.planes.routes.remove(CHANNEL, EPOCH).unwrap();
            }
            TerminalArbiter::scope_for_test(
                request,
                CALL_DEADLINE.scope(Instant::now() + Duration::from_secs(budget), dispatch),
            )
            .await
            .unwrap();
        } else {
            dispatch.await.unwrap();
        }
        expect_reply(&mut outgoing, name, FrameType::Response).await;
        grant::assert_no_effect(&f, ABILITY);
    }
}
