//! An automation asks `mail_address_new` for its Fonso.

use std::sync::atomic::{AtomicU64, Ordering};

use super::*;
use crate::{
    ability::{host_builtin, platform},
    budgets,
    mail_address::tool,
};
use cortexkit_role_tool_provider::{catalog::CatalogTool, TOOL_RESULT_V1_CAPABILITY};
use subc_protocol::{
    manifest::{ExecutionMode, ProviderRole},
    scope::{ParentState, ScopeParent},
};

mod resend;
mod samples;

const NAME: &str = "mail_address_new";
const FLOW: u16 = CHANNEL + 5;
const DESCRIPTION: &str = "Whether new mail arrived for the address you chose for this Fonso, without its sender, subject or text.";
const TEN_AM_MS: u64 = 36_000_000;

/// An automation's stamp. `agent` is the Fonso it names, `delegates` whether it
/// may act for that Fonso.
fn flow_stamp(agent: Option<&str>, delegates: bool) -> ScopeStamp {
    ScopeStamp::new(
        principal("basal").unwrap(),
        "mail-check",
        1,
        ScopeKind::Head,
    )
    .with_owner_authorized(true)
    .with_attributes(
        ScopeAttributes::new()
            .with_agent_id(agent.map(str::to_owned))
            .with_delegates(delegates)
            .with_flow_id(Some("mail-check-flow".into())),
    )
}

fn route(
    module: &str,
    stamp: Option<ScopeStamp>,
    mode: CallMode,
    readers: &[String],
) -> AcceptedBindFacts {
    let mut facts = AcceptedBindFacts::from_bind(
        &BindIdentity::new("test", "mail-check-session"),
        principal(module),
        None,
        Some(readers),
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
    .with_scope(stamp);
    facts.call_mode = mode;
    facts
}

async fn send(f: &Fixture, channel: u16, body: &Value) -> (FrameType, Value) {
    let (ty, reply) = send_bytes(f, channel, serde_json::to_vec(body).unwrap()).await;
    (ty, serde_json::from_slice(&reply).unwrap())
}

async fn send_bytes(f: &Fixture, channel: u16, body: Vec<u8>) -> (FrameType, Vec<u8>) {
    let frame = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        channel,
        1,
        7,
        body,
    )
    .unwrap();
    let (writer, mut outgoing) = mpsc::channel(8);
    crate::handle_frame_for_test(frame, &writer, &f.planes)
        .await
        .unwrap();
    let reply = tokio::time::timeout(HANG_GUARD, outgoing.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(outgoing.try_recv().is_err(), "one terminal reply");
    (reply.header.ty, reply.body)
}

async fn bind_flow(f: &Fixture, channel: u16, stamp: ScopeStamp) {
    bind_tool(f, channel, "basal", stamp, CallMode::Flow).await;
}

async fn catalog_row(f: &Fixture, channel: u16) -> Option<Value> {
    let (ty, catalog) = send(
        f,
        channel,
        &json!({"name": "tool.catalog", "arguments": {"params": {}}}),
    )
    .await;
    assert_eq!(ty, FrameType::Response, "{catalog}");
    catalog["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == NAME)
        .cloned()
}

#[cfg(mail_address_reviewed)]
pub(in super::super) async fn incoming_notice(f: &Fixture) -> Value {
    bind_flow(f, FLOW, flow_stamp(Some(AGENT), true)).await;
    let (ty, reply) = send(f, FLOW, &json!({"name": NAME, "arguments": {}})).await;
    assert_eq!(ty, FrameType::Response);
    reply
}

#[cfg(mail_address_reviewed)]
pub(in super::super) async fn incoming_notice_with_key(
    f: &Fixture,
    key: &str,
    deadline: tokio::time::Instant,
) -> Value {
    bind_flow(f, FLOW, flow_stamp(Some(AGENT), true)).await;
    static NEXT_CORR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let corr = NEXT_CORR.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let frame = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        FLOW,
        1,
        corr,
        serde_json::to_vec(&json!({"name": NAME, "arguments": {}, "call_key": key})).unwrap(),
    )
    .unwrap();
    let (writer, mut outgoing) = mpsc::channel(1);
    let terminal = std::sync::Arc::new(crate::TerminalArbiter::new(frame.clone()));
    let cancel = f.planes.cancellations.register((FLOW, 1, corr));
    cancel.bind_call(&terminal);
    let guard = std::sync::Arc::new(f.planes.health.enter_request());
    let (proxy, pending) = mpsc::channel(1);
    let planes = f.planes.clone();
    crate::run_arbitrated_route(
        async move { crate::handle_route_request(frame, &proxy, &planes).await },
        pending,
        writer,
        f.planes.clone(),
        cancel,
        guard,
        terminal,
        deadline,
        deadline,
    )
    .await;
    crate::call_record_supervisor::settled_in_order(&f.planes).await;
    let reply = outgoing.try_recv().unwrap();
    assert_eq!(reply.header.ty, FrameType::Response);
    assert!(outgoing.try_recv().is_err(), "one terminal reply");
    serde_json::from_slice(&reply.body).unwrap()
}

/// A rig with an automation that acts for the Fonso.
async fn automation() -> Option<Rig> {
    let rig = Rig::new()?;
    bind_flow(&rig.f, FLOW, flow_stamp(Some(AGENT), true)).await;
    Some(rig)
}

impl Rig {
    async fn ask(&self, arguments: Value, key: Option<&str>) -> Value {
        let mut body = json!({"name": NAME, "arguments": arguments});
        if let Some(key) = key {
            body["call_key"] = json!(key);
        }
        let (ty, reply) = send(&self.f, FLOW, &body).await;
        assert_eq!(ty, FrameType::Response, "{reply}");
        reply
    }

    fn set_mail_notice_clock(&mut self, now_ms: u64) -> Arc<AtomicU64> {
        let clock = Arc::new(AtomicU64::new(now_ms));
        Arc::get_mut(&mut self.f.planes.management)
            .unwrap()
            .abilities
            .ability_access_fixture
            .mail_notice_clock_ms = Some(Arc::clone(&clock));
        clock
    }

    /// From now on the automation's route reads tool-result/v1.
    fn declare_flow_reader(&self) {
        self.f.planes.routes.insert(
            FLOW,
            1,
            route(
                "basal",
                Some(flow_stamp(Some(AGENT), true)),
                CallMode::Flow,
                &[TOOL_RESULT_V1_CAPABILITY.to_string()],
            ),
        );
    }

    fn flow_record(&self) -> crate::journal::call_records::CallSnapshot {
        match self.f.planes.calls.lookup_exact("reserved:basal", KEY) {
            Lookup::Own(snapshot) => snapshot,
            other => panic!("expected the call's record: {other:?}"),
        }
    }
}

fn off() -> Value {
    json!({"outcome": "mail_address_off"})
}

#[test]
fn the_tool_and_its_capability_are_declared_exactly_where_the_ability_is_offered() {
    let bound = option_env!("CEREBELLUM_MAIL_ADDRESS_REVIEW_REVISION")
        .is_some_and(|key| !key.trim().is_empty());
    for os in [Platform::MacOs, Platform::Windows, Platform::Linux] {
        let offered = bound && os == Platform::MacOs;
        assert_eq!(tool::served(os), offered);
        assert_eq!(tool::declared(os).is_some(), offered);
        assert_eq!(
            tool::capability(os).as_deref(),
            offered.then_some("cap-mail-address/v1")
        );
    }

    let manifest = crate::manifest::build("cerebellum");
    let ProviderRole::ToolProvider { tools, .. } = &manifest.provides[0] else {
        panic!("the first role provides tools");
    };
    let row = tools.iter().find(|tool| tool.name == NAME);
    let here = bound && platform() == Platform::MacOs;
    assert_eq!(row.is_some(), here);
    let provides = manifest.capabilities.unwrap().provides;
    let capability = |name: &String| name == "cap-mail-address/v1";
    assert_eq!(provides.iter().any(capability), here);

    let declared = tool::definition();
    assert!(matches!(declared.execution_mode, ExecutionMode::Pure));
    assert_eq!(declared.description.as_deref(), Some(DESCRIPTION));

    // It isn't an operation of the ability, so programs get no name for it.
    let ability: Value =
        serde_json::from_slice(host_builtin(MAIL_ADDRESS).unwrap().manifest).unwrap();
    let operations = ability["operations"].as_array().unwrap();
    let names: Vec<_> = operations.iter().map(|op| op["name"].clone()).collect();
    assert_eq!(names, ["messages.list", "messages.get", "messages.reply"]);
}

#[tokio::test]
async fn without_the_release_key_the_tool_is_unknown() {
    if tool::served(Platform::MacOs) {
        return;
    }
    let f = Fixture::with_source(Platform::MacOs, FakeStore::default());
    bind_flow(&f, FLOW, flow_stamp(Some(AGENT), true)).await;
    assert!(catalog_row(&f, FLOW).await.is_none());
    let (ty, reply) = send(&f, FLOW, &json!({"name": NAME, "arguments": {}})).await;
    assert_eq!(ty, FrameType::Error);
    assert_eq!(reply["code"], "unknown_tool", "{reply}");
}

#[tokio::test]
async fn the_catalog_row_is_for_automations_only_and_needs_no_fonso() {
    let Some(rig) = Rig::new() else { return };
    let unnamed = CHANNEL + 6;
    bind_flow(&rig.f, unnamed, flow_stamp(None, false)).await;
    let row = catalog_row(&rig.f, unnamed).await.expect("the row");
    assert_eq!(row["modes"], json!(["flow"]));
    assert_eq!(row["description"], DESCRIPTION);
    assert_eq!(row["result_format"], "tool-result/v1");
    assert_eq!(row["emits_events"], false);
    assert_eq!(
        row["reply"],
        json!({"max_ms": budgets::MAIL_ADDRESS_NEW_REPLY_MAX_MS})
    );
    assert_eq!(
        row["input_schema"],
        json!({"type": "object", "additionalProperties": false,
            "properties": {"cursor": {"type": "string", "maxLength": 16384}}})
    );

    // Automations reads the catalog like this when it checks an installation.
    let install = CHANNEL + 7;
    rig.f
        .planes
        .routes
        .insert(install, 1, route("basal", None, CallMode::Classic, &[]));
    let (ty, catalog) = send(
        &rig.f,
        install,
        &json!({"name": "tool.catalog", "arguments": {"params": {}}, "call_key": "basal-catalog-read-0-1"}),
    )
    .await;
    assert_eq!(ty, FrameType::Response, "{catalog}");
    assert!(catalog["tools"].as_array().unwrap().contains(&row));

    let (_, views) = send(
        &rig.f,
        unnamed,
        &json!({"name": "tool.views", "arguments": {}}),
    )
    .await;
    assert!(!views.to_string().contains(NAME), "{views}");
}

#[tokio::test]
async fn the_first_check_gives_the_address_a_cursor_and_a_count_of_zero() {
    let Some(mut rig) = automation().await else {
        return;
    };
    rig.set_mail_notice_clock(TEN_AM_MS);
    let reply = rig.ask(json!({}), None).await;
    let cursor = reply["cursor"].as_str().unwrap();
    assert!(!cursor.is_empty() && cursor.len() <= 16 * 1024);
    assert_eq!(
        reply,
        json!({"address": ADDRESS, "cursor": cursor, "count": 0, "more": false})
    );
    // The person's permission is enough: no approval card and no other grant.
    assert_eq!(rig.f.service.opens(), 0);
    assert_eq!(rig.mail.questions(), [Question::State, Question::Page]);
    let journal = rig.journaled().await;
    assert_eq!(journal.len(), 1);
    assert_eq!(journal[0]["what"], NAME);
    assert_eq!(journal[0]["how"], "ok");
    assert_eq!(journal[0]["with"]["items"], 0);
    let export = rig.f.planes.activity_lines_for_test();
    assert!(!export.contains(cursor));

    let again = rig.ask(json!({"cursor": cursor}), None).await;
    assert_eq!(again, reply);
}

#[tokio::test]
async fn the_first_pass_excludes_even_earlier_mail_from_its_own_second() {
    let Some(mut rig) = automation().await else {
        return;
    };
    let clock = rig.set_mail_notice_clock(TEN_AM_MS + 900);
    let received_at_ms = TEN_AM_MS + 100;
    rig.mail.replace(vec![Message::new(
        "account-a",
        1,
        (received_at_ms / 1_000) as i64,
        ADDRESS,
    )]);

    let first = rig.ask(json!({}), None).await;
    assert_eq!(first["count"], 0);
    assert_eq!(first["more"], false);

    clock.store(TEN_AM_MS + 1_000, Ordering::Relaxed);
    let second = rig.ask(json!({"cursor": first["cursor"]}), None).await;
    assert_eq!(second["count"], 1);
    let third = rig.ask(json!({"cursor": second["cursor"]}), None).await;
    assert_eq!(third["count"], 0);
}

#[tokio::test]
async fn mail_arriving_while_the_first_check_waits_is_counted_by_the_next_pass() {
    let Some(mut rig) = automation().await else {
        return;
    };
    let clock = rig.set_mail_notice_clock(TEN_AM_MS);
    rig.mail.replace(vec![]);
    let held = rig.mail.hold_next(Question::State);

    let (first, ()) = tokio::join!(rig.ask(json!({}), None), async {
        tokio::time::timeout(HANG_GUARD, held.started)
            .await
            .unwrap()
            .unwrap();
        clock.store(TEN_AM_MS + 3_000, Ordering::Relaxed);
        rig.mail.replace(vec![Message::new(
            "account-a",
            1,
            (TEN_AM_MS / 1_000 + 1) as i64,
            ADDRESS,
        )]);
        held.release.send(()).unwrap();
    });
    assert_eq!(first["count"], 0);
    assert_eq!(first["more"], false);
    let second = rig.ask(json!({"cursor": first["cursor"]}), None).await;
    assert_eq!(second["count"], 1);
    let third = rig.ask(json!({"cursor": second["cursor"]}), None).await;
    assert_eq!(third["count"], 0);
}

#[tokio::test]
async fn new_mail_is_counted_once_and_a_cursor_from_another_permission_starts_over() {
    let Some(rig) = automation().await else {
        return;
    };
    let first = rig.ask(json!({}), None).await;
    let now = (crate::wall_clock_ms() / 1_000) as i64;
    let arrived = |number, address| Message::new("account-a", number, now - 60, address);
    rig.mail.replace(vec![
        arrived(11, ADDRESS),
        arrived(12, NEW_ADDRESS),
        arrived(13, ADDRESS),
    ]);
    let two = rig.ask(json!({"cursor": first["cursor"]}), None).await;
    assert_eq!((&two["count"], &two["more"]), (&json!(2), &json!(false)));
    assert!(two.get("reset").is_none());
    let next = json!({"cursor": two["cursor"]});
    let none = rig.ask(next.clone(), None).await;
    assert_eq!(none["count"], 0);
    let journal = rig.journaled().await;
    assert_eq!(journal[1]["with"]["items"], 2);
    let export = rig.f.planes.activity_lines_for_test();
    assert!(!export.contains(two["cursor"].as_str().unwrap()));

    change(&rig.grants(), Some(NEW_ADDRESS));
    let reset = rig.ask(next, None).await;
    assert_eq!(
        reset,
        json!({"address": NEW_ADDRESS, "cursor": reset["cursor"], "count": 0,
            "more": false, "reset": true})
    );
}

#[tokio::test]
async fn the_reply_leaves_in_the_format_the_route_declared() {
    let Some(mut rig) = automation().await else {
        return;
    };
    // The cursor in a first answer depends on the second in which the call began.
    // With the computer's own clock, the two answers below would differ whenever
    // a new second begins between the two calls.
    rig.set_mail_notice_clock(TEN_AM_MS);
    let plain = rig.ask(json!({}), None).await;
    assert!(plain.get("structuredContent").is_none());
    rig.declare_flow_reader();
    let reply = rig.ask(json!({}), None).await;
    assert_eq!(reply["structuredContent"], plain);
    assert_eq!(reply["content"], json!([{"type": "text", "text": "Done."}]));

    rig.mail.set_state(State::NotRunning);
    let closed = rig.ask(json!({}), None).await;
    let structured = &closed["structuredContent"];
    assert_eq!(structured["outcome"], "mail_unavailable");
    assert_eq!(structured["reason"], "not_running");
    change(&rig.grants(), None);
    let removed = rig.ask(json!({}), None).await;
    assert_eq!(removed["structuredContent"], off());
    // Both are expected answers, but the shared list of successful outcomes
    // doesn't name them, so the envelope calls them errors.
    for (reply, code) in [
        (&closed, "mail_unavailable"),
        (&removed, "mail_address_off"),
    ] {
        assert_eq!(reply["errorCode"], code, "{reply}");
        assert!(!crate::tool_result::is_success(code));
    }
}

#[tokio::test]
async fn every_other_route_is_refused_before_the_permission_or_mail_is_read() {
    let Some(rig) = Rig::new() else { return };
    let f = &rig.f;
    let fonso = || flow_stamp(Some(AGENT), true);
    let owner = || principal("prefrontal").unwrap();
    let worker = ScopeStamp::new(owner(), "mail-worker", 1, ScopeKind::Worker)
        .with_owner_authorized(true)
        .with_attributes(ScopeAttributes::new().with_agent_id(Some(AGENT.into())))
        .with_parent(Some(ScopeParent::new(owner(), "runner-ability-head", 1)))
        .with_parent_state(Some(ParentState::Linked));
    let orphaned = fonso()
        .with_parent(Some(ScopeParent::new(owner(), "runner-ability-head", 1)))
        .with_parent_state(Some(ParentState::Ended));
    let mut app = route("prefrontal", None, CallMode::Classic, &[]);
    app.principal = Some(Principal::Direct);
    bind_tool(
        f,
        CHANNEL,
        "thalamus-harness",
        head_stamp(),
        CallMode::Classic,
    )
    .await;
    let program = CHANNEL + 1;
    bind_tool(f, program, "basal", linked_run_stamp(), CallMode::Codemode).await;
    let program = f.planes.routes.get(program, 1).unwrap();

    let mode = "call_mode_unsupported";
    let agent = "ability_agent_required";
    let classic = CallMode::Classic;
    let flow = CallMode::Flow;
    let cases = [
        (
            "head",
            route("prefrontal", Some(head_stamp()), classic.clone(), &[]),
            mode,
        ),
        (
            "worker",
            route("prefrontal", Some(worker), classic.clone(), &[]),
            mode,
        ),
        ("program", program, mode),
        ("app", app, mode),
        (
            "another module",
            route("claustrum", None, classic.clone(), &[]),
            mode,
        ),
        (
            "an automation with the wrong call mode",
            route("basal", Some(fonso()), classic, &[]),
            mode,
        ),
        (
            "a head with the call mode of an automation",
            route("prefrontal", Some(head_stamp()), flow.clone(), &[]),
            agent,
        ),
        (
            "another module with an automation's stamp",
            route("claustrum", Some(fonso()), flow.clone(), &[]),
            agent,
        ),
        (
            "an automation without a Fonso",
            route("basal", Some(flow_stamp(None, false)), flow.clone(), &[]),
            agent,
        ),
        (
            "an automation that may not act for the Fonso it names",
            route(
                "basal",
                Some(flow_stamp(Some(AGENT), false)),
                flow.clone(),
                &[],
            ),
            agent,
        ),
        (
            "an automation whose parent has ended",
            route("basal", Some(orphaned), flow, &[]),
            agent,
        ),
    ];

    bind_flow(f, FLOW, fonso()).await;
    let row: CatalogTool =
        serde_json::from_value(catalog_row(f, FLOW).await.expect("the row")).unwrap();
    let pin = row.schema_pin().encode().unwrap();
    // The pin is one that an admitted automation can use.
    let (_, admitted) = send(
        f,
        FLOW,
        &json!({"name": NAME, "arguments": {}, "schema_pin": pin}),
    )
    .await;
    assert_eq!(admitted["count"], 0, "{admitted}");
    let loads = f.store().load_count();
    let asked = rig.mail.questions();

    let channel = CHANNEL + 8;
    for (label, facts, code) in cases {
        let caller = crate::journal::call_records::principal_label(facts.principal.as_ref());
        f.planes.routes.insert(channel, 1, facts);
        for pinned in [false, true] {
            for key in [None, Some(KEY)] {
                let mut body = json!({"name": NAME, "arguments": {}});
                if pinned {
                    body["schema_pin"] = json!(pin);
                }
                if let Some(key) = key {
                    body["call_key"] = json!(key);
                }
                let (ty, reply) = send(f, channel, &body).await;
                let label = format!("{label}, pinned {pinned}, key {key:?}: {reply}");
                if code == mode {
                    assert_eq!(ty, FrameType::Error, "{label}");
                    assert_eq!(reply["code"], code, "{label}");
                } else {
                    assert_eq!(ty, FrameType::Response, "{label}");
                    assert_eq!(reply, json!({"outcome": code}), "{label}");
                }
                assert!(
                    matches!(f.planes.calls.lookup_exact(&caller, KEY), Lookup::Unknown),
                    "{label}"
                );
            }
        }
    }
    assert_eq!(f.store().load_count(), loads);
    assert_eq!(rig.mail.questions(), asked);
    assert_eq!(f.service.opens(), 0);
}

#[tokio::test]
async fn without_a_permission_the_answer_is_off_and_mail_is_not_asked() {
    let Some(rig) = automation().await else {
        return;
    };
    change(&rig.grants(), None);
    assert_eq!(rig.ask(json!({}), None).await, off());
    assert!(rig.mail.questions().is_empty());
    assert_eq!(rig.f.service.opens(), 0, "no approval card");
    let journal = rig.journaled().await;
    assert_eq!(journal.len(), 1);
    assert_eq!(journal[0]["how"], "mail_address_off");
}

#[tokio::test]
async fn a_change_during_a_check_answers_off() {
    for address in [None, Some(NEW_ADDRESS)] {
        let Some(rig) = automation().await else {
            return;
        };
        let held = rig.mail.hold_next(Question::State);
        let (reply, ()) = tokio::join!(rig.ask(json!({}), None), async {
            tokio::time::timeout(HANG_GUARD, held.started)
                .await
                .unwrap()
                .unwrap();
            change(&rig.grants(), address);
            let _ = held.release.send(());
        });
        assert_eq!(reply, off(), "{address:?}");
        let journal = rig.journaled().await;
        assert_eq!(journal.len(), 1);
        assert_eq!(journal[0]["how"], "mail_address_off");
    }
}

#[tokio::test]
async fn a_change_before_the_check_reply_answers_off() {
    for state in [State::Ready, State::NotRunning] {
        for address in [None, Some(NEW_ADDRESS)] {
            let Some(mut rig) = automation().await else {
                return;
            };
            rig.mail.set_state(state);
            let grants = rig.grants();
            Arc::get_mut(&mut rig.f.planes.management)
                .unwrap()
                .abilities
                .ability_access_fixture
                .audit_written = Some(Box::new(move || change(&grants, address)));
            let reply = rig.ask(json!({}), Some(KEY)).await;
            assert_eq!(reply, off(), "{state:?} {address:?}");

            let journal = rig.journaled().await;
            assert_eq!(journal.len(), 1, "one line for the call");
            assert_eq!(journal[0]["how"], "mail_address_off");
            assert_eq!(
                rig.flow_record().outcome.as_deref(),
                Some("mail_address_off")
            );
        }
    }
}

#[tokio::test]
async fn a_closed_or_refused_mail_gives_its_reason_and_only_its_state_is_read() {
    for (state, reason) in [
        (State::NotRunning, "not_running"),
        (State::Refused, "not_permitted"),
        (State::NotAskedYet, "not_permitted"),
    ] {
        let Some(rig) = automation().await else {
            return;
        };
        rig.mail.set_state(state);
        let reply = rig.ask(json!({}), None).await;
        assert_eq!(reply["outcome"], "mail_unavailable");
        assert_eq!(reply["reason"], reason);
        assert_eq!(reply.as_object().unwrap().len(), 3, "{reply}");
        // The state question sends Mail nothing, so Mail can't open and macOS
        // has nothing to ask about.
        assert_eq!(rig.mail.questions(), [Question::State]);
        assert_eq!(rig.f.service.opens(), 0);
        assert_eq!(rig.journaled().await[0]["how"], "mail_unavailable");
    }
}

#[tokio::test]
async fn a_check_has_ten_seconds_and_a_silent_mail_ends_it_with_a_timeout() {
    let Some(rig) = automation().await else {
        return;
    };
    let body = json!({"name": NAME, "arguments": {}});
    let frame = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        FLOW,
        1,
        8,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap();
    assert_eq!(crate::wire::route_limits(&frame, &rig.f.planes).0, 10_000);

    // One question gets less than that, so that several fit into a check.
    let held = rig.mail.hold_next(Question::State);
    let asked = std::time::Instant::now();
    let (_, (started, deadline)) = tokio::join!(rig.ask(json!({}), None), async {
        let (_, deadline) = tokio::time::timeout(HANG_GUARD, held.started)
            .await
            .unwrap()
            .unwrap();
        let started = std::time::Instant::now();
        held.release.send(()).unwrap();
        (started, deadline)
    });
    let four = std::time::Duration::from_secs(4);
    assert!(deadline >= asked + four && deadline <= started + four);

    // The same check with less time left, so that this doesn't wait 10 seconds.
    let held = rig.mail.hold_next(Question::State);
    let (writer, mut outgoing) = mpsc::channel(1);
    let facts = rig.f.planes.routes.get(FLOW, 1).unwrap();
    let end = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
    crate::call_context::CALL_DEADLINE
        .scope(
            end,
            tool::handle(&frame, &writer, &facts, &rig.f.planes, Some(&json!({}))),
        )
        .await
        .unwrap();
    let reply: Value = serde_json::from_slice(&outgoing.recv().await.unwrap().body).unwrap();
    assert_eq!(reply["outcome"], "mail_unavailable", "{reply}");
    assert_eq!(reply["reason"], "timeout");
    drop(held);
}

#[tokio::test]
async fn an_invalid_input_is_refused_without_repeating_it() {
    let Some(rig) = automation().await else {
        return;
    };
    for arguments in [
        json!({"cursor": 7}),
        json!({"cursor": null}),
        json!({"cursor": "x".repeat(16 * 1024 + 1)}),
        json!({"private-member": true}),
        json!({"cursor": "", "private-member": true}),
        json!(["private-member"]),
        json!(null),
    ] {
        let reply = rig.ask(arguments, None).await;
        assert_eq!(reply, crate::ability::args_invalid());
    }
    assert!(rig.mail.questions().is_empty());
    let longest = rig
        .ask(json!({"cursor": "x".repeat(16 * 1024)}), None)
        .await;
    assert_eq!(longest["count"], 0, "{longest}");
    assert_eq!(longest["reset"], true);
}
