//! What the settings pages and Agent Coordination get, recorded from the real
//! handler.

use super::*;
use crate::{
    ability::{host_builtin, host_builtin_reviewed, MAIL_DRAFTS},
    test_support::{cause_samples, mail_address_samples::sample},
};

/// The one Fonso the fixture knows by name.
const MIRA: &str = AGENT;
const LIN: &str = "fonso-lin";
const MIRAS: &str = "mira.billing@example.com";
const LINS: &str = "orders@example.com";

/// A request as sent and its reply, both compared with their samples. The
/// person confirms if they are asked.
async fn exchange(f: &Fixture, request: &str, reply: &str, body: Value) -> Value {
    let body = serde_json::to_vec(&body).unwrap();
    sample(&format!("{request}.request"), &body);
    let frame = Frame::build(FrameType::Request, crate::control_flags(), 19, 1, 7, body).unwrap();
    let (writer, mut outgoing) = mpsc::channel(8);
    crate::handle_frame(frame, &writer, &f.planes)
        .await
        .unwrap();
    let mut answer = recv(&mut outgoing).await;
    if answer.header.channel == 0 {
        sample(&format!("{reply}.confirm"), &answer.body);
        allow(f, answer.header.corr);
        answer = recv(&mut outgoing).await;
    }
    assert_eq!(
        (answer.header.ty, answer.header.channel, answer.header.corr),
        (FrameType::Response, 19, 7)
    );
    assert!(outgoing.try_recv().is_err(), "one terminal reply");
    let mut answer_body = serde_json::from_slice(&answer.body).unwrap();
    if matches!(
        reply,
        "address-invalid" | "address-taken" | "address-taken.items"
    ) {
        let name = format!("ability_access.grant.{}", reply.replace('-', "_"));
        cause_samples::sample(&name, answer.header.ty, &answer_body);
        // This set is from before the causes. They are the only thing that came since.
        answer_body = cause_samples::without_causes(answer_body);
    }
    let bytes = match reply {
        "list" => without_desktop_mail_summary(
            std::str::from_utf8(&answer.body).unwrap(),
            &answer_body,
            "granted",
        ),
        _ => answer_body.to_string(),
    };
    sample(&format!("{reply}.reply"), bytes.as_bytes());
    answer_body
}

fn save(f: &Fixture, agent: &str, address: &str) {
    let row = GrantRow::for_mail_address(agent, address, "machine");
    let stamp = f.store().snapshot(agent, MAIL_ADDRESS).unwrap().stamp;
    f.store().compare_and_write(row, stamp).unwrap().unwrap();
}

#[tokio::test]
async fn settings_and_automations_match_the_recorded_samples() {
    let Some(mut f) = fixture() else { return };
    f.store().enable_unrestricted_mail_fixture(MIRA);
    f.store().enable_unrestricted_mail_fixture(LIN);
    f.planes
        .management
        .abilities
        .set_ability_fleet_identity(FleetIdentity::for_test(Fleet("Mira".into())));
    let source = FakeMail::new(vec![]);
    f.planes.mail_address = Some(Arc::new(MailWorker::start(source.clone()).unwrap()));
    let granted = json!({"result": {"state": "granted"}});
    let named = json!({"agent_id": MIRA, "ability": MAIL_ADDRESS});

    let ask = json!({"method": CHOICES, "params": named});
    let offer = exchange(&f, "choices", "choices.no-address", ask.clone()).await;
    let offer = &offer["result"];
    let grant = |params: Value| json!({"method": GRANT, "params": params});
    let single = |address: &str| grant(params(offer, MIRA, address));
    let calendar = choices(&f, ABILITY).await;
    let batch = |address: &str| {
        grant(json!({"agent_id": MIRA, "items": [
            item(grant_params(&calendar, first_pick(&calendar))),
            item(params(offer, MIRA, address)),
        ]}))
    };

    let wrong = single("Mira <mira.billing@example.com>");
    let refused = exchange(&f, "address-invalid", "address-invalid", wrong).await;
    assert_eq!(refused["detail"]["reason"], "address_invalid");
    save(&f, LIN, LINS);
    for (name, request) in [
        ("address-taken", single("Orders@example.com")),
        ("address-taken.items", batch("Orders@example.com")),
    ] {
        let refused = exchange(&f, name, name, request).await;
        assert_eq!(refused["outcome"], "address_taken");
        assert_eq!(refused["detail"]["agent_id"], LIN);
    }

    assert_eq!(exchange(&f, "grant", "grant", single(MIRAS)).await, granted);
    for (state, name) in [
        (State::Ready, "choices.saved"),
        (State::NotRunning, "choices.not-running"),
        (State::Refused, "choices.not-permitted"),
    ] {
        source.set_state(state);
        let shown = exchange(&f, "choices", name, ask.clone()).await;
        assert_eq!(shown["result"]["picks"], json!({"address": [MIRAS]}));
        assert_eq!(
            shown["result"].get("source_state").is_some(),
            state != State::Ready
        );
    }
    let get = json!({"method": GET, "params": named});
    assert_eq!(exchange(&f, "get", "get", get).await, granted);
    // The recorded list is that of a build compiled without the release key of
    // Mail Drafts. With it, the reply has one more ability.
    if !host_builtin_reviewed(host_builtin(MAIL_DRAFTS).unwrap(), Platform::MacOs) {
        let list = json!({"method": LIST, "params": {"agent_id": MIRA}});
        exchange(&f, "list", "list", list).await;
    }

    call(&f.planes, REVOKE, named).await;
    let saved = exchange(&f, "grant.items", "grant.items", batch(MIRAS)).await;
    assert_eq!(saved["result"]["items"][1]["ability"], MAIL_ADDRESS);

    f.planes
        .routes
        .insert(19, 1, facts(principal("prefrontal")));
    let ask = json!({"method": AUTOMATIONS, "params": {}});
    let listed = exchange(&f, "automations", "automations.listed", ask.clone()).await;
    assert_eq!(listed["result"]["items"].as_array().unwrap().len(), 2);
    for agent in [MIRA, LIN] {
        let named = json!({"agent_id": agent, "ability": MAIL_ADDRESS});
        call(&f.planes, REVOKE, named).await;
    }
    let none = exchange(&f, "automations", "automations.none", ask.clone()).await;
    assert_eq!(none, json!({"result": {"complete": true, "items": []}}));
    f.set_bytes(b"not JSON");
    let unknown = exchange(&f, "automations", "automations.incomplete", ask).await;
    assert_eq!(unknown["result"]["complete"], false);
}
