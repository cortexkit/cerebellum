use super::*;
use crate::{
    ability::MAIL_DRAFTS,
    ability_use::host_command::{Outcome, TestAdapter},
    journal::call_records::{CallState, Lookup},
    test_support::HANG_GUARD,
    TerminalArbiter,
};
use cerebellum_ability::package::builtin_mail_drafts_manifest;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::time::Instant;

mod draft;
mod send;
mod settlement;

const INPUT: &str = r#"{"to":["test@example.com"],"subject":"private-message-marker","body":"private-body-marker"}"#;
const ALT: &str = r#"{"to":["other@example.com"],"subject":"Other","body":"Other"}"#;

fn rig() -> Fixture {
    let f = Fixture::with_source(Platform::MacOs, FakeStore::default());
    f.head();
    f
}

fn with_adapter(f: &mut Fixture, adapter: TestAdapter) {
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .ability_access_fixture
        .invoke_app_command = Some(adapter);
}

fn seed(f: &Fixture) {
    let version =
        AbilityVersion::from_package(&parse_builtin(builtin_mail_drafts_manifest()).unwrap());
    let stamp = f.store().snapshot(AGENT, MAIL_DRAFTS).unwrap().stamp;
    f.store()
        .compare_and_write(
            GrantRow {
                agent_id: AGENT.into(),
                ability: version.ability,
                reach: version.reach,
                reach_digest: version.reach_digest,
                acts_allowed: version.acts,
                picks: Picks {
                    mail_address: None,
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
    let export = f.planes.browser.journal_export_for_test().await;
    for marker in [
        "private-message-marker",
        "private-body-marker",
        "test@example.com",
    ] {
        assert!(!export.contains(marker), "input in journal: {marker}");
    }
    export
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter_map(|row| (row["detail"]["event"] == "ability_use").then(|| row["detail"].clone()))
        .collect()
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
        .all(|row| row["outcome"] == "call_key_required" && row["command"] == "send"));
    assert_eq!(audited[6]["outcome"], "ability_grant_required");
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
        .ability_grants = Some(Arc::new(AbilityGrants::at_data_home(
        scratch.path(),
        Some("machine".into()),
    )));
    let (_, reply) = wire_call(&f, command("send", INPUT, "", None)).await;
    assert_eq!(reply["outcome"], "ability_grants_unavailable");
    no_card_or_read(&f);
}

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
        crate::ability_use::HOST_DECODED_AT.scope(end, async move {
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
    assert_eq!(audited[0]["command"], "send");
    assert_eq!(audited[0]["outcome"], "consent_denied");

    let mut f = rig();
    never_invoke(&mut f);
    seed(&f);
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .ability_access_fixture
        .fail_app_command_spawn = true;
    let (_, reply) = wire_call(&f, command("send", INPUT, "", Some("spawn-failure"))).await;
    assert_eq!(reply["outcome"], "internal_error");
    assert_eq!(snapshot(&f, "spawn-failure").state, CallState::Refused);
    let audited = audit(&f).await;
    assert_eq!(audited.len(), 1);
    assert_eq!(audited[0]["command"], "send");
    assert_eq!(audited[0]["outcome"], "internal_error");
    no_card_or_read(&f);
}

/// Sending or drafting an email reads nothing from a personal store, so it
/// marks nobody. It also leaves alone the mark of an earlier store read.
#[tokio::test]
async fn mail_commands_neither_mark_nor_clear_a_personal_read() {
    let mut f = rig();
    with_adapter(
        &mut f,
        Arc::new(|_, args| {
            let outcome = match args {
                cerebellum_ability::app_command::CommandArgs::MailCreateDraft(_) => {
                    Outcome::Created
                }
                cerebellum_ability::app_command::CommandArgs::MailSend(_) => Outcome::Sent,
            };
            Box::pin(async move { outcome })
        }),
    );
    seed(&f);
    f.seed_picks(AGENT, Token::Mail, &["first"]);
    let run = async |turn: &str| {
        for (action, status) in [("create_draft", "created"), ("send", "sent")] {
            let key = format!("{turn}-{action}");
            // The second request repeats the key, so it gets the first reply again.
            for _ in 0..2 {
                let (_, reply) = wire_call(&f, command(action, INPUT, "", Some(&key))).await;
                assert_eq!(reply["result"]["status"], status, "{reply}");
            }
        }
    };
    run("before").await;
    assert_eq!(f.marks("ability-head"), json!([]));

    let (_, read) = f
        .call(
            CHANNEL,
            "@cortexkit/ability-mail",
            "mailboxes.list",
            json!({}),
            None,
        )
        .await;
    assert_eq!(read["result"], json!({"items": []}), "{read}");
    assert_eq!(f.marks("ability-head"), json!(["desktop_app"]));
    run("after").await;
    assert_eq!(f.marks("ability-head"), json!(["desktop_app"]));
}
