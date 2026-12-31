//! What a run of Mail to one address leaves in the activity log, the call records
//! and the diagnostics: how each call ended, never what was read or typed.

use super::*;
use cerebellum::test_support::mail_privacy::address::{
    Fixture, ADDRESS, AGENT, COORDINATION, FLOW, FLOW_SCOPE, HEAD, HEAD_SCOPE, MAIL_ADDRESS,
    MARKERS, OTHER_ADDRESS, SETTINGS,
};

const TYPED: &str = "typed-text-marker";
const READ_KEY: &str = "reader-read-key";
const CHECK_KEY: &str = "reader-check-key";
const REPLY_KEY: &str = "reader-reply-key";
const DECLINED_KEY: &str = "reader-declined-key";
const LATE_CONTROL: &str = "mail-address-trace-control";

/// Sends one request and returns its reply. A confirmation asked for on the way
/// is given.
async fn call(f: &Fixture, channel: u16, body: Value) -> (FrameType, Value) {
    let (writer, mut outgoing) = mpsc::channel(8);
    let frame = Frame::build(
        FrameType::Request,
        control_flags(),
        channel,
        1,
        7,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap();
    handle_frame_for_test(frame, &writer, &f.planes)
        .await
        .unwrap();
    loop {
        let reply = tokio::time::timeout(HANG_GUARD, outgoing.recv())
            .await
            .unwrap()
            .unwrap();
        if reply.header.channel != 0 {
            return (
                reply.header.ty,
                serde_json::from_slice(&reply.body).unwrap(),
            );
        }
        assert!(String::from_utf8_lossy(&reply.body).contains("operator.confirm"));
        f.confirm(reply.header.corr);
    }
}

async fn settings(f: &Fixture, method: &str, params: Value) -> Value {
    let body = json!({"method": format!("ability_access.{method}"), "params": params});
    call(f, SETTINGS, body).await.1
}

async fn read(f: &Fixture, action: &str, input: Value, key: Option<&str>) -> (FrameType, Value) {
    let arguments = json!({"ability": MAIL_ADDRESS, "action": action, "input": input});
    let mut body = json!({"name": "ability_use", "arguments": arguments});
    if let Some(key) = key {
        body["call_key"] = json!(key);
    }
    call(f, HEAD, body).await
}

async fn check(f: &Fixture, arguments: Value, key: Option<&str>) -> Value {
    let mut body = json!({"name": "mail_address_new", "arguments": arguments});
    if let Some(key) = key {
        body["call_key"] = json!(key);
    }
    call(f, FLOW, body).await.1
}

fn text(value: &Value) -> String {
    value.as_str().expect("text").to_owned()
}

/// One reply, up to the person's answer. Returns the card and what the Fonso
/// gets.
async fn reply(f: &Fixture, id: &str, key: &str, choice: &str) -> (Value, Value) {
    let filed = json!({"elicitation_id": "el_1"});
    f.service.then(REQUEST, Reply::Result(filed));
    let (called, waiting) = oneshot::channel();
    let (answer, reply) = oneshot::channel();
    f.service
        .then(wire::CONSENT_AWAIT, Reply::Controlled { called, reply });
    let input = json!({"id": id, "text": "private-reply-marker"});
    let person = async {
        waiting.await.unwrap();
        let mut calls = f.service.calls().into_iter().rev();
        let (_, card) = calls.find(|(method, _)| method == REQUEST).unwrap();
        let answered = json!({
            "elicitation_id": "el_1", "state": "answered", "answered_choice_id": choice,
            "requester_ref": card["requester_ref"],
        });
        answer.send(answered).unwrap();
        card
    };
    let ((ty, given), card) = tokio::join!(read(f, "messages.reply", input, Some(key)), person);
    assert_eq!(ty, FrameType::Response, "{given}");
    (card, given)
}

pub(super) async fn scan(log: &Log) {
    let folder = cortexkit_test_support::ScratchDir::new("mail-address-markers");
    let Some(f) = Fixture::new(folder.join("journal").join("email-rules.json")) else {
        return;
    };
    let named = |agent: &str| json!({"agent_id": agent, "ability": MAIL_ADDRESS});
    let mut refusals = Vec::new();

    // The settings page: a wrong address, a save, and the same address for
    // another Fonso.
    let offer = settings(&f, "choices", named(AGENT)).await;
    let save = |agent: &str, address: &str| {
        let mut params = named(agent);
        params["reach_digest"] = offer["result"]["reach_digest"].clone();
        params["picks"] = json!({"address": [address]});
        params
    };
    let mistyped = format!("{TYPED} <{TYPED}@example.net>");
    let refused = settings(&f, "grant", save(AGENT, &mistyped)).await;
    assert_eq!(refused["detail"]["reason"], "address_invalid", "{refused}");
    refusals.push(refused);
    let saved = json!({"result": {"state": "granted"}});
    assert_eq!(settings(&f, "grant", save(AGENT, ADDRESS)).await, saved);
    let refused = settings(&f, "grant", save("another-reader", ADDRESS)).await;
    assert_eq!(refused["outcome"], "address_taken");
    refusals.push(refused);

    // The automation's first check, two new mails, and the lost reply again.
    let first = check(&f, json!({}), None).await;
    assert_eq!(first["count"], 0, "{first}");
    f.receive(2);
    let next = json!({"cursor": first["cursor"]});
    let two = check(&f, next.clone(), Some(CHECK_KEY)).await;
    assert_eq!(two["count"], 2, "{two}");
    assert_eq!(check(&f, next, Some(CHECK_KEY)).await, two);
    refusals.push(check(&f, json!({"cursor": 7, TYPED: TYPED}), None).await);

    // The Fonso lists and reads.
    let (_, listed) = read(&f, "messages.list", json!({"limit": 1}), Some(READ_KEY)).await;
    let id = text(&listed["result"]["items"][0]["id"]);
    let (_, full) = read(&f, "messages.get", json!({"id": id}), None).await;
    // It answers one: sent, the lost reply again, and one the person declines.
    let (mut card, sent) = reply(&f, &id, REPLY_KEY, "approve").await;
    assert_eq!(sent["result"]["status"], "sent", "{sent}");
    let input = json!({"id": id, "text": "private-reply-marker"});
    let (_, again) = read(&f, "messages.reply", input, Some(REPLY_KEY)).await;
    assert_eq!(again, sent);
    let (_, declined) = reply(&f, &id, DECLINED_KEY, "deny").await;
    assert_eq!(declined["outcome"], "declined");
    refusals.extend([sent, declined]);
    let shown = [&listed, &full, &two, &card].map(Value::to_string).concat();
    assert!(card["transient_preview"]["text"].take().is_string());
    refusals.push(card);
    for marker in MARKERS.iter().filter(|marker| {
        // Neither the next address, the account nor a Message-ID is ever shown.
        ![OTHER_ADDRESS, "private-inbox-account", "private-message-id"].contains(marker)
    }) {
        assert!(shown.contains(marker), "the run never showed {marker}");
    }
    for (action, input) in [
        ("messages.get", json!({"id": TYPED})),
        ("messages.get", json!({"id": 7, TYPED: TYPED})),
        ("messages.list", json!({"cursor": TYPED})),
    ] {
        refusals.push(read(&f, action, input, None).await.1);
    }
    let input = json!({"id": id, "text": TYPED, "to": [TYPED]});
    let refused = read(&f, "messages.reply", input, Some("reader-typed-key")).await;
    refusals.push(refused.1);
    let (ty, gone) = read(&f, "messages.list", json!({"limit": 1}), Some(READ_KEY)).await;
    assert_eq!(ty, FrameType::Error);
    assert_eq!(gone["code"], "call_result_not_retained");
    refusals.push(gone);

    // Another address, a closed Mail, and the permission taken away.
    assert_eq!(
        settings(&f, "grant", save(AGENT, OTHER_ADDRESS)).await,
        saved
    );
    let reset = check(&f, json!({"cursor": two["cursor"]}), None).await;
    assert_eq!(reset["reset"], true, "{reset}");
    f.close_mail();
    let choices = settings(&f, "choices", named(AGENT)).await;
    assert_eq!(choices["result"]["source_state"]["reason"], "not_running");
    refusals.push(check(&f, json!({}), None).await);
    refusals.push(read(&f, "messages.list", json!({}), None).await.1);
    let list = json!({"method": "ability_access.automations", "params": {}});
    let (_, automations) = call(&f, COORDINATION, list).await;
    assert_eq!(automations["result"]["items"][0]["agent_id"], AGENT);
    refusals.push(automations);
    settings(&f, "revoke", named(AGENT)).await;
    refusals.push(check(&f, json!({}), None).await);

    tracing::debug!("{LATE_CONTROL}");
    let logs = log.0.lock().unwrap().clone();
    assert!(String::from_utf8_lossy(&logs).contains(LATE_CONTROL));
    let journal = f.planes.activity_lines_for_test();
    let calls = f.call_file.contents().unwrap();
    let replies = std::fs::read(folder.join("journal").join("mail-replies.json")).unwrap();
    check_activity(&journal);
    let records = String::from_utf8(calls.clone()).unwrap();
    for identity in [
        READ_KEY,
        CHECK_KEY,
        REPLY_KEY,
        "reserved:prefrontal",
        "reserved:basal",
        HEAD_SCOPE,
        FLOW_SCOPE,
    ] {
        assert!(records.contains(identity), "{identity} is gone: {records}");
    }

    let given = [
        id,
        text(&listed["result"]["next_cursor"]),
        text(&first["cursor"]),
        text(&two["cursor"]),
        text(&reset["cursor"]),
    ];
    let given: Vec<_> = given.iter().map(String::as_str).collect();
    for (surface, bytes) in [
        ("journal", journal.into_bytes()),
        ("call records", calls),
        ("reply store", replies),
        ("tracing output", logs),
        (
            "refusals, results of replies, the card without its preview and what Agent Coordination reads",
            serde_json::to_vec(&refusals).unwrap(),
        ),
    ] {
        mail_privacy::excludes(surface, &bytes, MARKERS);
        mail_privacy::excludes(surface, &bytes, &given);
        mail_privacy::excludes(surface, &bytes, &[TYPED]);
    }
}

/// A read or refusal has one note; a send has a begin with a matching end.
fn check_activity(journal: &str) {
    const NOTE: &[&str] = &[
        "t", "do", "agent", "session", "by", "flow", "what", "where", "how", "with",
    ];
    const BEGIN: &[&str] = &[
        "t", "id", "do", "agent", "session", "by", "flow", "what", "where",
    ];
    const END: &[&str] = &["t", "id", "do", "how", "ms"];
    let mut ended = Vec::new();
    let mut sends = std::collections::BTreeSet::new();
    for line in journal.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let check_keys = |allowed: &[&str]| {
            assert!(
                row.as_object()
                    .unwrap()
                    .keys()
                    .all(|key| allowed.contains(&key.as_str())),
                "{row}"
            );
        };
        match row["do"].as_str() {
            Some("begin") if row["where"] == MAIL_ADDRESS => {
                check_keys(BEGIN);
                assert_eq!(row["what"], "messages.reply");
                assert!(sends.insert(text(&row["id"])));
            }
            Some("end") if sends.remove(&text(&row["id"])) => {
                check_keys(END);
                ended.push(format!("messages.reply: {}", text(&row["how"])));
            }
            Some("note")
                if row["where"] == MAIL_ADDRESS
                    && (row["what"] == "mail_address_new"
                        || text(&row["what"]).starts_with("messages.")) =>
            {
                check_keys(NOTE);
                let operation = text(&row["what"]);
                let operation = if operation == "mail_address_new" {
                    "check"
                } else {
                    &operation
                };
                let count = row["with"]["items"]
                    .as_u64()
                    .map_or_else(String::new, |count| format!(" {count}"));
                if let Some(with) = row.get("with") {
                    assert_eq!(with.as_object().unwrap().len(), 1);
                    assert!(with["items"].is_u64());
                }
                ended.push(format!("{operation}: {}{count}", text(&row["how"])));
            }
            _ => {}
        }
    }
    assert_eq!(
        ended,
        [
            "check: ok 0",
            "check: ok 2",
            "check: ability_args_invalid",
            "messages.list: ok 1",
            "messages.get: ok 1",
            "messages.reply: sent",
            "messages.reply: declined",
            "messages.get: mail_not_found",
            "messages.get: ability_input_invalid",
            "messages.list: ability_args_invalid",
            "messages.reply: ability_input_invalid",
            "check: ok 0",
            "check: mail_unavailable",
            "messages.list: mail_unavailable",
            "check: mail_address_off",
        ]
    );
}
