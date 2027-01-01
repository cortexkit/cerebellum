use super::*;
use crate::{
    ability::MAIL_DRAFTS, ability_use::host_command::TestAdapter, journal::call_records::Lookup,
    test_support::HANG_GUARD, TerminalArbiter,
};
#[cfg(app_commands_reviewed)]
use crate::{ability_use::host_command::Outcome, journal::call_records::CallState};
use cerebellum_ability::package::builtin_mail_drafts_manifest;
#[cfg(app_commands_reviewed)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use tokio::time::Instant;

#[cfg(mail_reviewed)]
mod disclosure;
// Without Mail's own review key, a build refuses every Mail command.
#[cfg(app_commands_reviewed)]
mod draft;
#[cfg(all(unix, photoshop_export_reviewed))]
mod photoshop;
#[cfg(app_commands_reviewed)]
mod send;
#[cfg(app_commands_reviewed)]
mod settlement;

#[cfg(mail_reviewed)]
mod restriction_harness;
#[cfg(mail_reviewed)]
pub(crate) use restriction_harness::CommandHarness;

const INPUT: &str = r#"{"to":["test@example.com"],"subject":"private-message-marker","body":"private-body-marker"}"#;
const ALT: &str = r#"{"to":["other@example.com"],"subject":"Other","body":"Other"}"#;

fn rig() -> Fixture {
    let f = Fixture::with_source(Platform::MacOs, FakeStore::default());
    f.store().enable_unrestricted_mail_fixture(AGENT);
    f.head();
    f
}

fn with_adapter(f: &mut Fixture, adapter: TestAdapter) {
    cerebellum_ability_service::for_tests::ability::set_invoke_app_command(
        &mut Arc::get_mut(&mut f.planes.management).unwrap().abilities,
        Some(adapter),
    );
}

fn seed(f: &Fixture) {
    seed_builtin(f, builtin_mail_drafts_manifest());
}

fn seed_builtin(f: &Fixture, manifest: &[u8]) {
    seed_owner_with(f.store(), AGENT, manifest);
}

#[cfg(mail_reviewed)]
fn seed_owner(store: &AbilityGrants, owner: &str) {
    seed_owner_with(store, owner, builtin_mail_drafts_manifest());
}

fn seed_owner_with(store: &AbilityGrants, owner: &str, manifest: &[u8]) {
    let version = AbilityVersion::from_package(&parse_builtin(manifest).unwrap());
    let stamp = store.snapshot(owner, &version.ability).unwrap().stamp;
    store
        .compare_and_write(
            GrantRow {
                agent_id: owner.into(),
                ability: version.ability,
                reach: version.reach,
                reach_digest: version.reach_digest,
                acts_allowed: version.acts,
                picks: Picks {
                    apps: vec![],
                    sites: vec![],
                    stores: Default::default(),
                },
                granted_at_ms: 1,
                machine_uuid: None,
            },
            stamp,
        )
        .unwrap()
        .unwrap();
}

fn command(action: &str, input: &str, extra: &str, key: Option<&str>) -> String {
    let key = key.map_or_else(String::new, |key| format!(r#", "call_key":"{key}""#));
    format!(
        r#"{{"name":"ability_use","arguments":{{"ability":"{MAIL_DRAFTS}","action":"{action}","input":{input}{extra}}}{key}}}"#
    )
}

fn raw(channel: u16, corr: u64, body: impl Into<Vec<u8>>) -> Frame {
    Frame::build(
        FrameType::Request,
        crate::control_flags(),
        channel,
        1,
        corr,
        body.into(),
    )
    .unwrap()
}

async fn wire_call(f: &Fixture, body: impl Into<Vec<u8>>) -> (FrameType, Value) {
    exchange(f, raw(CHANNEL, 7, body)).await
}

async fn exchange(f: &Fixture, frame: Frame) -> (FrameType, Value) {
    let (writer, mut outgoing) = mpsc::channel(8);
    crate::handle_frame_for_test(frame, &writer, &f.planes)
        .await
        .unwrap();
    let reply = receive(&mut outgoing).await;
    assert!(outgoing.try_recv().is_err(), "one terminal reply");
    reply
}

async fn receive(outgoing: &mut mpsc::Receiver<Frame>) -> (FrameType, Value) {
    let reply = tokio::time::timeout(HANG_GUARD, outgoing.recv())
        .await
        .unwrap()
        .unwrap();
    (
        reply.header.ty,
        serde_json::from_slice(&reply.body).unwrap(),
    )
}

fn snapshot(f: &Fixture, key: &str) -> crate::journal::call_records::CallSnapshot {
    let Lookup::Own(snapshot) = f.planes.calls.lookup_exact("reserved:prefrontal", key) else {
        panic!("expected a call record for {key}");
    };
    snapshot
}

async fn audit(f: &Fixture) -> Vec<Value> {
    let export = f.planes.activity_lines_for_test();
    for marker in [
        "private-message-marker",
        "private-body-marker",
        "test@example.com",
    ] {
        let contains = |line: &str| line.contains(marker);
        assert!(contains(&json!({"subject":marker}).to_string()));
        assert!(!contains(&export), "input in activity log: {marker}");
    }
    activity_endings(&export, &["create_draft", "send"])
}

fn no_card_or_read(f: &Fixture) {
    assert_eq!(f.service.opens(), 0);
    assert!(f.source.steps.lock().unwrap().is_empty());
}

fn never_invoke(f: &mut Fixture) {
    with_adapter(
        f,
        Arc::new(|_, _| panic!("a refused request must never reach the adapter")),
    );
}

#[cfg(app_commands_reviewed)]
#[tokio::test]
async fn duplicate_envelopes_win_over_pin_and_replay_even_when_the_last_name_is_not_ability_use() {
    let mut f = rig();
    never_invoke(&mut f);
    let (_, settled) = wire_call(&f, command("send", "{}", "", Some("settled"))).await;
    assert_eq!(settled["outcome"], "ability_input_invalid");
    let record_count = f.planes.calls.record_count();
    for (ability, action) in [(MAIL_DRAFTS, "send"), ("@example/packaged", "read")] {
        for selected in ["new", "settled"] {
            for pin in ["", r#", "schema_pin":"invalid""#] {
                for member in ["call_key", r"call_\u006bey", "arguments", r"argumen\u0074s"] {
                    let args =
                        format!(r#"{{"ability":"{ability}","action":"{action}","input":{INPUT}}}"#);
                    let duplicate = if member.starts_with("call_") {
                        format!(r#""{member}":"other", "call_key":"{selected}","arguments":{args}"#)
                    } else {
                        format!(r#""{member}":{{}},"arguments":{args},"call_key":"{selected}""#)
                    };
                    let body = format!(r#"{{"name":"ability_use",{duplicate}{pin}}}"#);
                    assert!(
                        serde_json::from_str::<Value>(&body).is_ok(),
                        "fixture must be JSON"
                    );
                    assert_envelope_error(
                        wire_call(&f, body).await,
                        &format!("{ability}, {selected}, {member}, pin={pin}"),
                    );
                }
            }
        }
    }
    for names in [
        r#""name":"ability_use","name":"tool.catalog""#,
        r#""name":"tool.catalog","name":"ability_use""#,
        r#""n\u0061me":"\u0061bility_use","name":"tool.catalog""#,
        r#""name":"tool.catalog","n\u0061me":"\u0061bility_use""#,
    ] {
        assert_envelope_error(
            wire_call(
                &f,
                format!(r#"{{{names},"call_key":"settled","arguments":{{}}}}"#),
            )
            .await,
            names,
        );
    }
    assert_envelope_error(
        wire_call(
            &f,
            command("send", INPUT, "", None)
                .replace("\"arguments\":", "\"arguments\":{},\"arguments\":"),
        )
        .await,
        "keyless repeated arguments",
    );
    assert_eq!(f.planes.calls.record_count(), record_count);
    assert_eq!(snapshot(&f, "settled").state, CallState::Refused);
    assert_eq!(
        wire_call(&f, r#"{"name":"tool.catalog","arguments":{}}"#)
            .await
            .0,
        FrameType::Response
    );

    // Non-command ability input still uses the parsed value, not the raw duplicate check.
    f.seed(AGENT);
    let (ty, reply) = wire_call(
        &f,
        format!(r#"{{"name":"ability_use","arguments":{{"ability":"{CALENDAR}","action":"calendars.list","input":{{"limit":1,"limit":2}}}}}}"#),
    ).await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    assert_eq!(reply["result"]["items"], json!([]));
}

fn assert_envelope_error((ty, reply): (FrameType, Value), case: &str) {
    assert_eq!(ty, FrameType::Error, "{case}: {reply}");
    assert_eq!(reply["code"], "invalid_request", "{case}: {reply}");
    assert_eq!(reply["detail"]["field"], "request", "{case}: {reply}");
    assert_eq!(
        reply["message"],
        cortexkit_role_tool_provider::errors::invalid_request(
            "request",
            "tool request must have unique top-level members"
        )
        .message
    );
}

#[cfg(app_commands_reviewed)]
#[tokio::test]
async fn dispatch_preserves_duplicate_and_padded_input_through_key_and_step_removal() {
    let mut f = rig();
    never_invoke(&mut f);
    seed(&f);
    let padded = INPUT.replacen('{', &format!("{{{}", " ".repeat(512 * 1024)), 1);
    for (action, keyed) in [
        ("send", true),
        ("create_draft", true),
        ("create_draft", false),
    ] {
        let cases = [
            (
                INPUT.replacen(
                    '{',
                    r#"{"from":"first@example.com","from":"second@example.com","#,
                    1,
                ),
                "".into(),
                "duplicate_member",
            ),
            (
                INPUT.replacen('{', r#"{"to":["first@example.com"],"#, 1),
                "".into(),
                "duplicate_member",
            ),
            (
                INPUT.replacen('{', r#"{"t\u006f":["first@example.com"],"#, 1),
                "".into(),
                "duplicate_member",
            ),
            (padded.clone(), "".into(), "too_large"),
            (
                padded.clone(),
                format!(r#", "input":{ALT}"#),
                "duplicate_member",
            ),
            (
                INPUT.into(),
                format!(r#", "ability":"{MAIL_DRAFTS}""#),
                "duplicate_member",
            ),
            (
                INPUT.into(),
                format!(r#", "action":"{action}""#),
                "duplicate_member",
            ),
            (
                INPUT.into(),
                format!(r#", "input":{ALT}"#),
                "duplicate_member",
            ),
        ];
        for (i, (input, extra, reason)) in cases.into_iter().enumerate() {
            let key = format!("{action}-{i}");
            let body = command(action, &input, &extra, keyed.then_some(&key));
            let body = if keyed {
                body
            } else {
                format!(r#"{},"step":17}}"#, &body[..body.len() - 1])
            };
            let (ty, reply) = wire_call(&f, body).await;
            assert_eq!(ty, FrameType::Response, "{reply}");
            assert_eq!(reply["outcome"], "ability_input_invalid");
            assert_eq!(reply["detail"], json!({"field":"","reason_code":reason}));
            if keyed {
                assert_eq!(snapshot(&f, &key).state, CallState::Refused);
            }
        }
    }
    no_card_or_read(&f);
    assert_eq!(audit(&f).await.len(), 24);
}

#[cfg(app_commands_reviewed)]
#[tokio::test]
async fn key_requirement_precedes_nested_checks_and_turn_on_but_not_store_usability() {
    let mut f = rig();
    never_invoke(&mut f);
    f.bind(
        CHANNEL + 1,
        "commands-flow",
        true,
        Some(AGENT),
        true,
        ABILITY_USE_CAPABILITY,
    );
    let padded = INPUT.replacen('{', &format!("{{{}", " ".repeat(512 * 1024)), 1);
    for channel in [CHANNEL, CHANNEL + 1] {
        for (input, extra) in [("{}", ""), (&padded, ""), (INPUT, r#", "action":"send""#)] {
            let (ty, reply) =
                exchange(&f, raw(channel, 7, command("send", input, extra, None))).await;
            assert_eq!(ty, FrameType::Response);
            assert_eq!(reply["outcome"], "call_key_required");
        }
    }
    let (_, missing) = exchange(
        &f,
        raw(
            CHANNEL + 1,
            7,
            command("send", INPUT, "", Some("flow-miss")),
        ),
    )
    .await;
    assert_eq!(missing["outcome"], "ability_grant_required");
    let row = f.planes.calls.lookup_exact("reserved:basal", "flow-miss");
    assert!(matches!(row, Lookup::Own(row) if row.state == CallState::Refused));
    let audited = audit(&f).await;
    assert_eq!(audited.len(), 7);
    assert!(audited[..6]
        .iter()
        .all(|row| row["how"] == "call_key_required" && row["what"] == "send"));
    assert_eq!(audited[6]["how"], "ability_grant_required");
    no_card_or_read(&f);

    let mut f = rig();
    never_invoke(&mut f);
    let scratch = cortexkit_test_support::ScratchDir::new("unusable-command-grants");
    let dir = scratch.path().join("cortexkit/cerebellum/journal");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(crate::ability_grants::STORE_FILE),
        b"not a grant store",
    )
    .unwrap();
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .abilities
        .ability_grants = Some(Arc::new(AbilityGrants::at_data_home(
        scratch.path(),
        Some("machine".into()),
    )));
    let (_, reply) = wire_call(&f, command("send", INPUT, "", None)).await;
    assert_eq!(reply["outcome"], "ability_grants_unavailable");
    no_card_or_read(&f);
}

#[cfg(app_commands_reviewed)]
#[tokio::test]
async fn a_command_without_original_bytes_or_linked_arbiter_refuses() {
    let mut f = rig();
    never_invoke(&mut f);
    seed(&f);
    let (writer, mut outgoing) = mpsc::channel(8);
    let frame = raw(CHANNEL, 7, command("create_draft", INPUT, "", None));
    TerminalArbiter::scope_for_test(frame.clone(), async {
        crate::handle_tool_request(
            frame,
            &writer,
            &f.planes,
            &crate::CallObservation::new(),
            Default::default(),
        )
        .await
        .unwrap();
    })
    .await;
    assert_eq!(receive(&mut outgoing).await.1["outcome"], "internal_error");

    let frame = raw(CHANNEL, 8, command("send", INPUT, "", Some("unlinked")));
    crate::handle_keyed_tool_request(frame, &writer, &f.planes)
        .await
        .unwrap();
    assert_eq!(receive(&mut outgoing).await.1["outcome"], "internal_error");
    assert_eq!(snapshot(&f, "unlinked").state, CallState::Refused);
    no_card_or_read(&f);
}

#[cfg(app_commands_reviewed)]
#[tokio::test]
async fn command_preparation_checks_the_original_deadline_before_the_key_and_after_decode() {
    let mut f = rig();
    never_invoke(&mut f);
    let (writer, mut outgoing) = mpsc::channel(8);
    let expired = raw(CHANNEL, 7, command("send", "{}", "", None));
    crate::call_context::CALL_DEADLINE
        .scope(
            Instant::now(),
            TerminalArbiter::scope_for_test(
                expired.clone(),
                crate::handle_keyed_tool_request(expired, &writer, &f.planes),
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        receive(&mut outgoing).await.1["outcome"],
        "ability_deadline"
    );

    let valid = raw(
        CHANNEL,
        8,
        command("send", INPUT, "", Some("expired-in-preparation")),
    );
    let end = Instant::now() + HANG_GUARD;
    let terminal = Arc::new(TerminalArbiter::new(valid.clone()));
    let cancellation = f.planes.cancellations.register((CHANNEL, 1, 8));
    let guard = Arc::new(f.planes.health.enter_request());
    let (proxy, frames) = mpsc::channel(8);
    let planes = f.planes.clone();
    crate::run_arbitrated_route(
        cerebellum_ability_service::for_tests::ability_use::HOST_DECODED_AT
            .scope(end, async move {
                crate::handle_keyed_tool_request(valid, &proxy, &planes).await
            }),
        frames,
        writer,
        f.planes.clone(),
        cancellation,
        guard,
        terminal,
        end,
        end,
    )
    .await;
    assert_eq!(
        receive(&mut outgoing).await.1["outcome"],
        "ability_deadline"
    );
    assert_eq!(
        snapshot(&f, "expired-in-preparation").state,
        CallState::Refused
    );
    no_card_or_read(&f);
}

#[cfg(app_commands_reviewed)]
#[tokio::test]
async fn denied_turn_on_and_failed_spawn_are_audited_once_by_the_handler() {
    let mut f = rig();
    never_invoke(&mut f);
    let (called, started) = tokio::sync::oneshot::channel();
    let (finish, reply) = tokio::sync::oneshot::channel();
    f.service
        .then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id":ASK})),
        )
        .then(wire::CONSENT_AWAIT, Reply::Controlled { called, reply });
    let respond = async {
        started.await.unwrap();
        let calls = f.service.calls();
        let (_, card) = calls
            .iter()
            .find(|(method, _)| method == wire::CONSENT_REQUEST)
            .unwrap();
        assert_eq!(card["card_picks"]["sections"][0]["key"], "app_commands");
        assert!(card.get("transient_preview").is_none());
        finish
            .send(json!({"elicitation_id":ASK,"state":"answered","answered_choice_id":"decline"}))
            .unwrap();
    };
    let ((_, reply), ()) = tokio::time::timeout(HANG_GUARD, async {
        tokio::join!(
            wire_call(&f, command("send", INPUT, "", Some("turn-on-denied"))),
            respond
        )
    })
    .await
    .unwrap();
    assert_eq!(reply["outcome"], "consent_denied");
    assert_eq!(
        f.service
            .calls()
            .iter()
            .filter(|(method, _)| method == wire::CONSENT_REQUEST)
            .count(),
        1
    );
    assert!(f.source.steps.lock().unwrap().is_empty());
    let audited = audit(&f).await;
    assert_eq!(audited.len(), 1);
    assert_eq!(audited[0]["what"], "send");
    assert_eq!(audited[0]["how"], "consent_denied");

    let mut f = rig();
    never_invoke(&mut f);
    seed(&f);
    cerebellum_ability_service::for_tests::ability::set_fail_app_command_spawn(
        &mut Arc::get_mut(&mut f.planes.management).unwrap().abilities,
        true,
    );
    let (_, reply) = wire_call(&f, command("send", INPUT, "", Some("spawn-failure"))).await;
    assert_eq!(reply["outcome"], "internal_error");
    assert_eq!(snapshot(&f, "spawn-failure").state, CallState::Refused);
    let audited = audit(&f).await;
    assert_eq!(audited.len(), 1);
    assert_eq!(audited[0]["what"], "send");
    assert_eq!(audited[0]["how"], "internal_error");
    no_card_or_read(&f);
}
