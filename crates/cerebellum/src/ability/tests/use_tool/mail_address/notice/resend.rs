//! An automation repeats a check whose reply it lost, with the same call key.

use super::*;
use crate::journal::call_records::{
    Begin, CallScope, DispatchEvidence, ReplayAction, ReplayTool, ScopeIdentity, Settlement,
};

const CALLER: &str = "reserved:basal";

fn now_second() -> i64 {
    (crate::wall_clock_ms() / 1_000) as i64
}

/// Mail for the address that arrived a minute ago.
fn arrived(number: u64) -> Message {
    Message::new("account-a", number, now_second() - 60, ADDRESS)
}

impl Rig {
    /// From now on the automation's route reads only the bare result object.
    fn declare_plain_flow_reader(&self) {
        self.f.planes.routes.insert(
            FLOW,
            1,
            route(
                "basal",
                Some(flow_stamp(Some(AGENT), true)),
                CallMode::Flow,
                &[],
            ),
        );
    }

    /// The cursor of a first check, after which two mails arrive.
    async fn cursor_before_two_new_mails(&self) -> Value {
        let first = self.ask(json!({}), None).await;
        self.set_mail(&[11, 12]);
        json!({"cursor": first["cursor"]})
    }

    fn set_mail(&self, numbers: &[u64]) {
        self.mail
            .replace(numbers.iter().map(|number| arrived(*number)).collect());
    }

    /// Repeats the check and expects no more than that its reply is gone.
    async fn assert_not_retained(&self, channel: u16, input: &Value, label: &str) {
        let resend = json!({"name": NAME, "arguments": input, "call_key": KEY});
        let (ty, reply) = send(&self.f, channel, &resend).await;
        assert_eq!(ty, FrameType::Error, "{label}: {reply}");
        assert_eq!(reply["code"], "call_result_not_retained", "{label}");
        for private in ["example.com", "cursor", "count"] {
            assert!(!reply.to_string().contains(private), "{label}: {reply}");
        }
    }
}

#[tokio::test]
async fn mail_release_replay_uses_its_own_deadline_long_after_the_first_reply() {
    use tokio::time::{self, Duration, Instant};
    let Some(rig) = automation().await else {
        return;
    };
    let input = rig.cursor_before_two_new_mails().await;
    let original_deadline = Instant::now() + Duration::from_secs(4);
    let original = crate::call_context::CALL_DEADLINE
        .scope(original_deadline, rig.ask(input.clone(), Some(KEY)))
        .await;
    assert_eq!(original["count"], 2);
    let questions = rig.mail.questions();
    time::pause();
    time::advance(Duration::from_secs(60)).await;
    time::resume();
    assert!(Instant::now() > original_deadline);
    let replay = crate::call_context::CALL_DEADLINE
        .scope(
            Instant::now() + Duration::from_secs(4),
            rig.ask(input, Some(KEY)),
        )
        .await;
    assert_eq!(original, replay);
    assert_eq!(rig.mail.questions(), questions);
}

#[tokio::test]
async fn mail_release_a_retained_error_needs_authority_in_both_encodings() {
    let Some(rig) = automation().await else {
        return;
    };
    *rig.f
        .planes
        .call_record_workers
        .rewrite_settlement_frame
        .lock()
        .unwrap() = Some(Box::new(|mut frame| {
        frame.header.ty = FrameType::Error;
        crate::egress::replace_body(
            &mut frame,
            serde_json::to_vec(&json!({"code": "test_error", "message": "test private detail"}))
                .unwrap(),
        );
        frame
    }));
    let input = rig.cursor_before_two_new_mails().await;
    let request = json!({"name": NAME, "arguments": input, "call_key": KEY});
    let (ty, first) = send(&rig.f, FLOW, &request).await;
    assert_eq!(ty, FrameType::Response);
    assert_eq!(first["count"], 2);
    let asked = rig.mail.questions();
    let (ty, control) = send(&rig.f, FLOW, &request).await;
    assert_eq!(
        ty,
        FrameType::Error,
        "the permitted reply really has no result"
    );
    assert_eq!(control["message"], "test private detail");

    rig.grants()
        .observe_mail_limit(AGENT, std::num::NonZeroU64::MIN)
        .unwrap();
    let limited = crate::ability_grants::GuardRefusal::MailLimited.code();
    rig.declare_flow_reader();
    let (ty, enveloped) = send(&rig.f, FLOW, &request).await;
    assert_eq!(ty, FrameType::Response);
    assert_eq!(enveloped["structuredContent"], json!({"outcome": limited}));
    assert_eq!(enveloped["errorCode"], limited);
    assert!(!enveloped.to_string().contains("test private detail"));
    rig.declare_plain_flow_reader();
    assert_eq!(
        send(&rig.f, FLOW, &request).await,
        (FrameType::Response, json!({"outcome": limited}))
    );
    assert_eq!(rig.mail.questions(), asked);
}

#[tokio::test]
async fn a_resend_gets_the_same_count_and_cursor_in_the_declared_format() {
    for declared_first in [false, true] {
        let Some(rig) = automation().await else {
            return;
        };
        let input = rig.cursor_before_two_new_mails().await;
        if declared_first {
            rig.declare_flow_reader();
        }
        let lost = rig.ask(input.clone(), Some(KEY)).await;
        let asked = rig.mail.questions();
        // What is in the inbox by now doesn't matter: nothing looks again.
        rig.mail.replace(vec![]);
        assert_eq!(rig.ask(input.clone(), Some(KEY)).await, lost);

        // The other reader gets the same result in its own format.
        let (plain, enveloped) = if declared_first {
            rig.declare_plain_flow_reader();
            (rig.ask(input, Some(KEY)).await, lost)
        } else {
            rig.declare_flow_reader();
            (lost, rig.ask(input, Some(KEY)).await)
        };
        assert_eq!(plain["count"], 2);
        assert_eq!(plain["address"], ADDRESS);
        assert_eq!(enveloped["structuredContent"], plain);
        assert_eq!(
            enveloped["content"],
            json!([{"type": "text", "text": "Done."}])
        );
        assert_eq!(rig.mail.questions(), asked, "Mail wasn't asked again");
        assert_eq!(rig.journaled().await.len(), 2, "the resends didn't run");

        // The reply is held only in memory.
        let stored = String::from_utf8(rig.records.contents().unwrap()).unwrap();
        assert!(!stored.contains("example.com"), "{stored}");
        assert!(!stored.contains(plain["cursor"].as_str().unwrap()));
    }
}

#[tokio::test]
async fn a_resend_after_the_permission_changed_answers_off() {
    for state in [State::Ready, State::NotRunning] {
        // Saving the same address again is a new permission too.
        for address in [None, Some(NEW_ADDRESS), Some(ADDRESS)] {
            let Some(rig) = automation().await else {
                return;
            };
            rig.mail.set_state(state);
            let reply = rig.ask(json!({}), Some(KEY)).await;
            match state {
                State::Ready => assert_eq!(reply["address"], ADDRESS),
                _ => assert_eq!(reply["outcome"], "mail_unavailable"),
            }
            let asked = rig.mail.questions();
            change(&rig.grants(), address);
            for _ in 0..2 {
                let resent = rig.ask(json!({}), Some(KEY)).await;
                assert_eq!(resent, off(), "{state:?} {address:?}");
            }
            assert_eq!(rig.mail.questions(), asked);
            assert_eq!(rig.f.service.opens(), 0, "no approval card");
        }
    }
}

#[tokio::test]
async fn an_expected_answer_is_the_same_on_a_resend() {
    for closed in [false, true] {
        let Some(rig) = automation().await else {
            return;
        };
        let outcome = if closed {
            rig.mail.set_state(State::NotRunning);
            "mail_unavailable"
        } else {
            change(&rig.grants(), None);
            "mail_address_off"
        };
        rig.declare_flow_reader();
        let first = rig.ask(json!({}), Some(KEY)).await;
        assert_eq!(first["structuredContent"]["outcome"], outcome);
        assert_eq!(first["errorCode"], outcome);
        rig.mail.set_state(State::Ready);
        assert_eq!(rig.ask(json!({}), Some(KEY)).await, first);

        rig.declare_plain_flow_reader();
        let plain = rig.ask(json!({}), Some(KEY)).await;
        assert_eq!(plain, first["structuredContent"]);
        assert_eq!(rig.journaled().await.len(), 1, "the resends didn't run");
    }
}

#[tokio::test]
async fn once_the_reply_is_gone_only_a_new_call_with_the_old_cursor_counts() {
    enum Meanwhile {
        Nothing,
        OneMovedAway,
        AddressChanged,
    }
    use Meanwhile::*;

    for restarted in [false, true] {
        for meanwhile in [Nothing, OneMovedAway, AddressChanged] {
            let Some(mut rig) = automation().await else {
                return;
            };
            let input = rig.cursor_before_two_new_mails().await;
            let lost = rig.ask(input.clone(), Some(KEY)).await;
            assert_eq!(lost["count"], 2);
            let asked = rig.mail.questions();
            if restarted {
                rig.f.planes.calls = Arc::new(CallRecords::open(
                    Box::new(rig.records.clone()),
                    crate::wall_clock_ms(),
                ));
            } else {
                let facts = rig.f.planes.routes.get(FLOW, 1).unwrap();
                let conversation = &facts.identity.conversation_key;
                rig.f.planes.calls.end_conversation(conversation);
            }
            rig.assert_not_retained(FLOW, &input, "gone").await;
            assert_eq!(rig.mail.questions(), asked);

            match meanwhile {
                Nothing => {}
                OneMovedAway => rig.set_mail(&[12]),
                AddressChanged => change(&rig.grants(), Some(NEW_ADDRESS)),
            }
            let mut found = rig.ask(input, Some("mail-check-new-key")).await;
            let expected = match meanwhile {
                Nothing => json!({"address": ADDRESS, "count": 2, "more": false}),
                OneMovedAway => json!({"address": ADDRESS, "count": 1, "more": false}),
                AddressChanged => {
                    json!({"address": NEW_ADDRESS, "count": 0, "more": false, "reset": true})
                }
            };
            let cursor = found.as_object_mut().unwrap().remove("cursor");
            assert!(cursor.unwrap().is_string());
            assert_eq!(found, expected);
        }
    }
}

#[tokio::test]
async fn a_failed_check_whose_reply_is_gone_is_not_reported_as_perhaps_never_run() {
    let Some(mut rig) = automation().await else {
        return;
    };
    rig.mail.set_state(State::NotRunning);
    let reply = rig.ask(json!({}), Some(KEY)).await;
    assert_eq!(reply["outcome"], "mail_unavailable");
    rig.f.planes.calls = Arc::new(CallRecords::open(
        Box::new(rig.records.clone()),
        crate::wall_clock_ms(),
    ));
    rig.assert_not_retained(FLOW, &json!({}), "restarted").await;
}

#[tokio::test]
async fn a_held_count_without_its_permission_is_never_sent_again() {
    let Some(rig) = automation().await else {
        return;
    };
    let facts = rig.f.planes.routes.get(FLOW, 1).unwrap();
    let now = crate::wall_clock_ms();
    // Everything of the caller matches. Only the grant isn't bound.
    let Begin::Execute(ticket) = rig.f.planes.calls.begin_tool(
        CALLER,
        KEY,
        &facts.identity.conversation_key,
        CallScope::Recorded(facts.scope.as_ref().map(ScopeIdentity::from_stamp)),
        Default::default(),
        now,
        Some(ReplayTool {
            name: Some(NAME.into()),
            agent: Some(AGENT.into()),
            action: ReplayAction::Plane(NAME.into()),
        }),
    ) else {
        panic!("a new call key");
    };
    let held = json!({"address": ADDRESS, "cursor": "held-cursor", "count": 2, "more": false});
    let held = Frame::build(
        FrameType::Response,
        crate::control_flags(),
        FLOW,
        1,
        1,
        serde_json::to_vec(&held).unwrap(),
    )
    .unwrap();
    rig.f.planes.calls.settle(
        ticket,
        Settlement::from_reply(&held, DispatchEvidence::default()),
        now,
    );
    rig.assert_not_retained(FLOW, &json!({}), "unbound").await;
    rig.declare_flow_reader();
    rig.assert_not_retained(FLOW, &json!({}), "unbound, enveloped")
        .await;
    assert!(rig.mail.questions().is_empty());
}

#[tokio::test]
async fn the_key_gives_another_fonso_or_conversation_nothing() {
    let Some(rig) = automation().await else {
        return;
    };
    let input = rig.cursor_before_two_new_mails().await;
    let lost = rig.ask(input.clone(), Some(KEY)).await;
    let asked = rig.mail.questions();

    let facts = |stamp| route("basal", Some(stamp), CallMode::Flow, &[]);
    let same = || flow_stamp(Some(AGENT), true);
    let mut other_scope = same();
    other_scope.scope_epoch = 2;
    let mut other_conversation = facts(same());
    other_conversation.identity.conversation_key = "another-conversation".into();
    let channel = CHANNEL + 8;
    for (label, facts) in [
        (
            "another Fonso",
            facts(flow_stamp(Some("fixture-lin"), true)),
        ),
        ("another scope", facts(other_scope)),
        ("another conversation", other_conversation),
    ] {
        rig.f.planes.routes.insert(channel, 1, facts);
        rig.assert_not_retained(channel, &input, label).await;
    }
    assert_eq!(rig.mail.questions(), asked);
    assert_eq!(rig.ask(input, Some(KEY)).await, lost, "still held");
}

#[tokio::test]
async fn a_withdrawal_says_the_check_ended_but_not_what_it_found() {
    let Some(rig) = automation().await else {
        return;
    };
    let input = rig.cursor_before_two_new_mails().await;
    let lost = rig.ask(input.clone(), Some(KEY)).await;
    let record = rig.flow_record();
    assert_eq!(record.state, CallState::Replied);
    assert!(record.reply.is_none(), "no reader of the record gets it");

    let withdraw = json!({"name": "tool.withdraw", "arguments": {"call_key": KEY}});
    let (ty, answer) = send(&rig.f, FLOW, &withdraw).await;
    assert_eq!(ty, FrameType::Response, "{answer}");
    assert_eq!(
        answer,
        json!({"answer": "completed", "outcome": null, "result_retained": false})
    );
    let late = rig
        .f
        .planes
        .calls
        .late_results(
            CALLER,
            &cortexkit_role_tool_provider::late_results::LateResultsRequest::new(),
            crate::wall_clock_ms(),
        )
        .unwrap();
    assert!(late.entries.is_empty());
    assert_eq!(rig.ask(input, Some(KEY)).await, lost, "still held");
}
