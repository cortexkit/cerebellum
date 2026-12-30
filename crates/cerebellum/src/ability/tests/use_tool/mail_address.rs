//! A Fonso reads the mail for its address through `ability_use`.
//!
//! These need a build that serves the ability, so without its release key each
//! test returns at once. `mail_address/reads_tests.rs` covers what the replies
//! hold in every build.

use std::sync::Arc;

use super::{
    runner::{bind_tool, head_stamp, linked_run_stamp},
    *,
};
use crate::{
    ability::MAIL_ADDRESS,
    journal::call_records::{
        withdraw_answer, CallRecords, CallState, InMemoryCallRecordStorage, Lookup,
    },
    mail_address::{
        fake::{FakeMail, FakePermission, Message, Question},
        MailWorker, State,
    },
    test_support::HANG_GUARD,
};
use cerebellum_ability::{
    items::Address,
    package::{codemode_operation_name, HOST_BUILTINS},
};
use subc_protocol::call_mode::CallMode;

mod guide;
mod list_samples;
mod notice;
#[cfg(mail_address_reviewed)]
pub(super) use notice::{incoming_notice, incoming_notice_with_key};
#[cfg(mail_address_reviewed)]
mod reply;

pub(super) const ADDRESS: &str = "invoices@example.com";
const NEW_ADDRESS: &str = "orders@example.com";
const KEY: &str = "mail-read-key";

struct Rig {
    f: Fixture,
    mail: FakeMail,
    records: InMemoryCallRecordStorage,
}

fn message(number: u64, address: &str) -> Message {
    Message::new("account-a", number, 1_000 + number as i64, address)
}

fn required() -> Value {
    json!({"outcome": "ability_grant_required",
        "remedy": "Turn on this ability in this Fonso's settings."})
}

pub(super) fn save_address(store: &AbilityGrants, address: &str) {
    store.enable_unrestricted_mail_fixture(AGENT);
    let builtin = HOST_BUILTINS
        .iter()
        .find(|builtin| builtin.name == MAIL_ADDRESS)
        .unwrap();
    let version = AbilityVersion::from_package(&parse_builtin(builtin.manifest).unwrap());
    let row = GrantRow {
        agent_id: AGENT.into(),
        ability: version.ability,
        reach_digest: version.reach_digest,
        acts_allowed: version.acts,
        reach: version.reach,
        granted_at_ms: 1,
        machine_uuid: None,
        picks: Picks {
            mail_address: Some(address.into()),
            apps: vec![],
            sites: vec![],
            stores: Default::default(),
        },
    };
    let stamp = store.snapshot(AGENT, MAIL_ADDRESS).unwrap().stamp;
    store.compare_and_write(row, stamp).unwrap().unwrap();
}

/// The person removes the permission, or saves another address in its place.
fn change(store: &AbilityGrants, address: Option<&str>) {
    match address {
        Some(address) => save_address(store, address),
        None => {
            store.revoke(AGENT, MAIL_ADDRESS).unwrap().unwrap();
        }
    }
}

/// From now on the route reads tool-result/v1.
fn declare_tool_result_reader(f: &Fixture) {
    let scope = f.planes.routes.get(CHANNEL, 1).unwrap().scope;
    let mut facts = AcceptedBindFacts::from_bind(
        &BindIdentity::new("ability-use-fixture", "session"),
        principal("prefrontal"),
        None,
        Some(&[cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.to_string()]),
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
    .with_scope(scope);
    facts.effective_capability_scope = Some(vec![ABILITY_USE_CAPABILITY.into()]);
    f.planes.routes.insert(CHANNEL, 1, facts);
}

impl Rig {
    fn new() -> Option<Self> {
        option_env!("CEREBELLUM_MAIL_ADDRESS_REVIEW_REVISION")
            .filter(|key| !key.trim().is_empty())?;
        let mut f = Fixture::with_source(Platform::MacOs, FakeStore::default());
        let mail = FakeMail::new(vec![message(1, ADDRESS), message(2, NEW_ADDRESS)]);
        f.planes.mail_address = Some(Arc::new(MailWorker::start(mail.clone()).unwrap()));
        let records = InMemoryCallRecordStorage::new();
        f.planes.calls = Arc::new(CallRecords::open(
            Box::new(records.clone()),
            crate::wall_clock_ms(),
        ));
        f.head();
        save_address(f.store(), ADDRESS);
        Some(Self { f, mail, records })
    }

    fn grants(&self) -> Arc<AbilityGrants> {
        Arc::clone(
            self.f
                .planes
                .management
                .abilities
                .ability_grants
                .as_ref()
                .unwrap(),
        )
    }

    async fn read(&self, action: &str, input: Value, key: Option<&str>) -> Value {
        let (ty, reply) = self.f.call(CHANNEL, MAIL_ADDRESS, action, input, key).await;
        assert_eq!(ty, FrameType::Response, "{reply}");
        reply
    }

    async fn list(&self) -> Value {
        self.read("messages.list", json!({}), None).await
    }

    async fn only_id(&self) -> Value {
        let reply = self.list().await;
        let items = reply["result"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{reply}");
        items[0]["id"].clone()
    }

    async fn journaled(&self) -> Vec<Value> {
        let export = self.f.planes.activity_lines_for_test();
        for private in [ADDRESS, NEW_ADDRESS, "sender@", "Fictional", "account-a"] {
            assert!(!export.contains(private), "{private} is in the journal");
        }
        export
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|row| row["where"] == MAIL_ADDRESS && row["do"] == "note")
            .collect()
    }

    fn record(&self) -> crate::journal::call_records::CallSnapshot {
        match self.f.planes.calls.lookup_exact("reserved:prefrontal", KEY) {
            Lookup::Own(snapshot) => snapshot,
            other => panic!("expected the call's record: {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_program_gets_the_result_object_of_both_operations() {
    let Some(rig) = Rig::new() else { return };
    let names: Vec<_> = ["messages.list", "messages.get"]
        .map(codemode_operation_name)
        .into();
    assert_eq!(names, ["messages_list", "messages_get"]);

    let runner = "thalamus-harness";
    bind_tool(&rig.f, CHANNEL, runner, head_stamp(), CallMode::Classic).await;
    let program = CHANNEL + 1;
    bind_tool(
        &rig.f,
        program,
        "basal",
        linked_run_stamp(),
        CallMode::Codemode,
    )
    .await;
    let call = |action, input| rig.f.call(program, MAIL_ADDRESS, action, input, None);
    let (_, listed) = call("messages.list", json!({"limit": 5})).await;
    let items = listed["result"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{listed}");
    assert_eq!(items[0]["subject"], "Fictional subject 1");
    assert!(listed["result"].get("next_cursor").is_none());
    let (_, read) = call("messages.get", json!({"id": items[0]["id"]})).await;
    assert_eq!(read["ability"], MAIL_ADDRESS);
    assert_eq!(read["action"], "messages.get");
    assert_eq!(read["result"]["item"]["body"], "Fictional text.");
    assert_eq!(read["result"]["item"]["id"], items[0]["id"]);
    // Reading mail through an ability doesn't mark a session as private.
    assert_eq!(
        rig.f.planes.private_content.state_for_test(),
        (vec![], vec![])
    );
}

#[tokio::test]
async fn a_direct_call_shows_only_done_and_keeps_the_result_for_programs() {
    let Some(rig) = Rig::new() else { return };
    let plain = rig.list().await;
    declare_tool_result_reader(&rig.f);

    let id = plain["result"]["items"][0]["id"].clone();
    for (action, input) in [
        ("messages.list", json!({})),
        ("messages.get", json!({"id": id})),
    ] {
        let reply = rig.read(action, input, None).await;
        assert_eq!(reply["content"], json!([{"type": "text", "text": "Done."}]));
        let structured = &reply["structuredContent"];
        assert_eq!(structured["action"], action);
        match action {
            "messages.list" => assert_eq!(structured, &plain),
            _ => assert_eq!(structured["result"]["item"]["body"], "Fictional text."),
        }
    }
}

#[tokio::test]
async fn a_list_continues_only_under_the_permission_it_began_with() {
    let Some(rig) = Rig::new() else { return };
    rig.mail
        .replace((1..=3).map(|n| message(n, ADDRESS)).collect());
    let listed = rig.read("messages.list", json!({"limit": 2}), None).await;
    assert_eq!(listed["result"]["items"].as_array().unwrap().len(), 2);
    let input = json!({"limit": 2, "cursor": listed["result"]["next_cursor"]});
    let rest = rig.read("messages.list", input.clone(), None).await;
    let items = rest["result"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{rest}");
    assert_eq!(items[0]["subject"], "Fictional subject 1");
    assert!(rest["result"].get("next_cursor").is_none());

    change(&rig.grants(), Some(NEW_ADDRESS));
    let asked = rig.mail.questions();
    let refused = rig.read("messages.list", input, None).await;
    assert_eq!(refused, crate::ability::args_invalid());
    assert_eq!(rig.mail.questions(), asked);
    let export = rig.f.planes.activity_lines_for_test();
    assert!(!export.contains(listed["result"]["next_cursor"].as_str().unwrap()));
}

#[tokio::test]
async fn a_list_of_the_largest_mails_never_becomes_too_large_a_result() {
    let Some(rig) = Rig::new() else { return };
    let entry = Address {
        name: Some("n".repeat(300)),
        address: "a".repeat(300),
    };
    rig.mail.replace(
        (1..=50)
            .map(|number| {
                let mut message = message(number, ADDRESS);
                let details = &mut message.full.details;
                details.mail.to.extend(vec![entry.clone(); 255]);
                details.mail.cc = vec![entry.clone(); 256];
                details.subject = Some(format!("{number} {}", "s".repeat(20_000)));
                message
            })
            .collect(),
    );
    declare_tool_result_reader(&rig.f);
    let mut numbers = Vec::new();
    let mut input = json!({"limit": 50});
    loop {
        let reply = rig.read("messages.list", input.clone(), None).await;
        let structured = &reply["structuredContent"];
        assert!(
            structured.get("outcome").is_none(),
            "{}",
            structured["outcome"]
        );
        for item in structured["result"]["items"].as_array().unwrap() {
            let subject = item["subject"].as_str().unwrap();
            numbers.push(subject.split_once(' ').unwrap().0.parse::<u64>().unwrap());
        }
        let Some(cursor) = structured["result"].get("next_cursor") else {
            break;
        };
        assert!(numbers.len() < 50, "the last mail ends the list");
        input["cursor"] = cursor.clone();
    }
    assert_eq!(numbers, (1..=50).rev().collect::<Vec<_>>());
}

#[tokio::test]
async fn without_a_permission_mail_is_not_asked() {
    let Some(rig) = Rig::new() else { return };
    change(&rig.grants(), None);
    assert_eq!(rig.list().await, required());
    assert!(rig.mail.questions().is_empty());
    assert_eq!(rig.f.service.opens(), 0, "no approval card");
}

#[tokio::test]
async fn a_closed_or_refused_mail_gives_its_reason_and_only_its_state_is_read() {
    let open = "Mail is closed on this computer: ask the person to open it, then try again.";
    // One sentence for a person macOS never asked and for one who refused.
    let allow = "macOS doesn't let Alfonso control Mail: ask the person to allow it when macOS asks, or in System Settings if they refused before.";
    for (state, reason, message) in [
        (State::NotRunning, "not_running", open),
        (State::Refused, "not_permitted", allow),
        (State::NotAskedYet, "not_permitted", allow),
    ] {
        let Some(rig) = Rig::new() else { return };
        rig.mail.set_state(state);
        for (action, input) in [
            ("messages.list", json!({})),
            ("messages.get", json!({"id": "made-up"})),
        ] {
            assert_eq!(
                rig.read(action, input, None).await,
                json!({"outcome": "mail_unavailable", "reason": reason, "message": message}),
                "{action} {state:?}"
            );
        }
        // The state question sends Mail nothing, so Mail can't open and macOS
        // has nothing to ask about.
        assert_eq!(rig.mail.questions(), [Question::State; 2]);
        assert_eq!(rig.f.service.opens(), 0, "no approval card");
        for line in rig.journaled().await {
            assert_eq!(line["how"], "mail_unavailable");
        }
    }
}

#[tokio::test]
async fn a_change_during_a_read_withholds_it_and_hides_the_old_address() {
    for (action, question) in [
        ("messages.list", Question::Page),
        ("messages.list", Question::Details),
        ("messages.get", Question::One),
    ] {
        for address in [None, Some(NEW_ADDRESS)] {
            let Some(rig) = Rig::new() else { return };
            let id = rig.only_id().await;
            let input = match action {
                "messages.get" => json!({"id": id}),
                _ => json!({}),
            };
            let held = rig.mail.hold_next(question);
            let (reply, ()) = tokio::join!(rig.read(action, input, None), async {
                tokio::time::timeout(HANG_GUARD, held.started)
                    .await
                    .unwrap()
                    .unwrap();
                change(&rig.grants(), address);
                let _ = held.release.send(());
            });
            assert_eq!(reply, required(), "{question:?} {address:?}");
            let journal = rig.journaled().await;
            assert_eq!(journal.len(), 2);
            assert_eq!(journal[1]["how"], "ability_grant_required");

            if address.is_some() {
                let reply = rig.list().await;
                let items = reply["result"]["items"].as_array().unwrap();
                assert_eq!(items.len(), 1, "{reply}");
                assert_eq!(items[0]["to"][0]["address"], NEW_ADDRESS);
                assert_eq!(
                    rig.read("messages.get", json!({"id": id}), None).await,
                    json!({"outcome": "mail_not_found"})
                );
            }
        }
    }
}

#[tokio::test]
async fn a_change_at_the_last_queue_withholds_the_reply_and_its_count() {
    for action in ["messages.list", "messages.get"] {
        for address in [None, Some(NEW_ADDRESS)] {
            let Some(rig) = Rig::new() else { return };
            let input = match action {
                "messages.get" => json!({"id": rig.only_id().await}),
                _ => json!({}),
            };
            let before = rig.journaled().await.len();
            let grants = rig.grants();
            *rig.f
                .planes
                .egress_deadlines
                .mail_before_queue
                .lock()
                .unwrap() = Some(Box::new(move |_| {
                Box::pin(async move { change(&grants, address) })
            }));
            let reply = rig.read(action, input, Some(KEY)).await;
            assert_eq!(reply, required(), "{action} {address:?}");

            let journal = rig.journaled().await;
            assert_eq!(journal.len(), before + 1, "one line for the call");
            assert_eq!(journal[before]["how"], "ability_grant_required");
            assert_eq!(journal[before]["what"], action);
            assert!(journal[before]["with"].get("items").is_none());
            assert_eq!(
                rig.record().outcome.as_deref(),
                Some("ability_grant_required")
            );
        }
    }
}

#[tokio::test]
async fn a_successful_read_is_never_held_or_repeated() {
    for action in ["messages.list", "messages.get"] {
        for moved in [false, true] {
            let Some(mut rig) = Rig::new() else { return };
            let input = match action {
                "messages.get" => json!({"id": rig.only_id().await}),
                _ => json!({}),
            };
            let reply = rig.read(action, input.clone(), Some(KEY)).await;
            assert!(reply["result"].is_object(), "{reply}");
            let asked = rig.mail.questions();
            if moved {
                rig.mail.replace(vec![]);
            }

            let record = rig.record();
            assert_eq!(record.state, CallState::Replied);
            assert!(record.reply.is_none());
            assert_eq!(
                withdraw_answer(&record),
                json!({"answer": "completed", "outcome": null, "result_retained": false})
            );
            let late = rig
                .f
                .planes
                .calls
                .late_results(
                    "reserved:prefrontal",
                    &cortexkit_role_tool_provider::late_results::LateResultsRequest::new(),
                    crate::wall_clock_ms(),
                )
                .unwrap();
            assert!(late.entries.is_empty());

            for restarted in [false, true] {
                if restarted {
                    rig.f.planes.calls = Arc::new(CallRecords::open(
                        Box::new(rig.records.clone()),
                        crate::wall_clock_ms(),
                    ));
                }
                let (ty, resent) = rig
                    .f
                    .call(CHANNEL, MAIL_ADDRESS, action, input.clone(), Some(KEY))
                    .await;
                assert_eq!(ty, FrameType::Error, "{resent}");
                assert_eq!(resent["code"], "call_result_not_retained");
                let resent = resent.to_string();
                assert!(!resent.contains("Fictional") && !resent.contains("example.com"));
            }
            assert_eq!(rig.mail.questions(), asked, "the read ran once");
            let stored = String::from_utf8(rig.records.contents().unwrap()).unwrap();
            for private in ["Fictional", "example.com", "account-a"] {
                assert!(!stored.contains(private), "{private}: {stored}");
            }
        }
    }
}

#[tokio::test]
async fn a_failed_read_is_held_like_any_refusal() {
    let Some(rig) = Rig::new() else { return };
    let missing = json!({"outcome": "mail_not_found"});
    let input = json!({"id": "made-up"});
    let key = Some(KEY);
    assert_eq!(
        rig.read("messages.get", input.clone(), key).await,
        missing.clone()
    );
    let asked = rig.mail.questions();
    assert_eq!(rig.read("messages.get", input, key).await, missing);
    assert_eq!(rig.mail.questions(), asked);
}

#[tokio::test]
async fn a_read_waiting_for_mail_never_starts_once_the_permission_is_gone() {
    let Some(rig) = Rig::new() else { return };
    let held = rig.mail.hold_next(Question::State);
    let worker = Arc::clone(rig.f.planes.mail_address.as_ref().unwrap());
    let other = tokio::spawn(async move {
        worker
            .state(std::time::Instant::now() + HANG_GUARD)
            .await
            .unwrap()
    });
    tokio::time::timeout(HANG_GUARD, held.started)
        .await
        .unwrap()
        .unwrap();
    let (reply, ()) = tokio::join!(rig.list(), async {
        let worker = rig.f.planes.mail_address.as_ref().unwrap();
        worker.wait_for_queued(2).await;
        change(&rig.grants(), None);
    });
    assert_eq!(reply, required());
    held.release.send(()).unwrap();
    other.await.unwrap();
    assert_eq!(
        rig.mail.questions(),
        [Question::State],
        "only the other one"
    );
}

#[tokio::test]
async fn an_automation_can_read_no_mail_and_never_makes_macos_ask() {
    let Some(mut rig) = Rig::new() else {
        return;
    };
    rig.mail.set_state(State::NotAskedYet);
    let (permission, _answer) = FakePermission::new(&rig.mail);
    let worker = MailWorker::start(rig.mail.clone()).unwrap();
    rig.f.planes.mail_address = Some(Arc::new(worker.asking_with(permission.clone())));
    let flow = CHANNEL + 1;
    let capability = ABILITY_USE_CAPABILITY;
    rig.f
        .bind(flow, "reading-flow", true, Some(AGENT), true, capability);
    // Without an address the answer is the same: a missing permission would make
    // Automations ask the person for one.
    for address in [Some(ADDRESS), None] {
        change(&rig.grants(), address);
        for (action, input) in [
            ("messages.list", json!({})),
            ("messages.get", json!({"id": "made-up"})),
        ] {
            let call = rig.f.call(flow, MAIL_ADDRESS, action, input, None);
            let (_, reply) = call.await;
            let detail = json!({"tool": "ability_use", "mode": "flow", "action": action});
            assert_eq!(
                reply,
                json!({"outcome": "call_mode_unsupported", "detail": detail})
            );
        }
    }
    assert_eq!(rig.mail.questions(), []);
    assert_eq!(permission.counts(), (0, 0));
}
