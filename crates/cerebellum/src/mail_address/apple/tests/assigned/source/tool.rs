use std::sync::atomic::AtomicU16;

use subc_protocol::{
    call_mode::CallMode,
    scope::{ParentState, ScopeAttributes, ScopeKind, ScopeParent, ScopeStamp},
    BindIdentity, Frame, FrameType, Principal, RouteTarget,
};

use super::*;
use crate::{
    journal::call_records::{CallRecords, InMemoryCallRecordStorage},
    mail_address::source::tool::Config,
    AcceptedBindFacts, HealthState, Planes,
};

const HEAD: u16 = 10;
const NOW: u64 = 10_000_000;
static CORR: AtomicU16 = AtomicU16::new(1);

fn principal(module: &str) -> Principal {
    Principal::Reserved {
        module_id: module.into(),
    }
}

fn route(module: &str, stamp: Option<ScopeStamp>) -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        &BindIdentity::new("test", "chat"),
        Some(principal(module)),
        None,
        None,
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
    .with_scope(stamp)
}

fn head(owner: &str) -> AcceptedBindFacts {
    route(
        "prefrontal",
        Some(
            ScopeStamp::new(principal("prefrontal"), "chat", 7, ScopeKind::Head)
                .with_owner_authorized(true)
                .with_attributes(
                    ScopeAttributes::new()
                        .with_agent_id(Some(owner.into()))
                        .with_delegates(true),
                ),
        ),
    )
}

fn program(planes: &Planes) -> AcceptedBindFacts {
    let stamp = ScopeStamp::new(principal("prefrontal"), "program", 1, ScopeKind::Ephemeral)
        .with_owner_authorized(true)
        .with_attributes(
            ScopeAttributes::new()
                .with_agent_id(Some(A.into()))
                .with_run_id(Some("program".into())),
        )
        .with_parent(Some(ScopeParent::new(principal("prefrontal"), "chat", 7)))
        .with_parent_state(Some(ParentState::Linked));
    let mut run = route("basal", Some(stamp.clone()));
    run.call_mode = CallMode::Codemode;
    run.with_codemode_head(&planes.routes.run_head(&stamp).unwrap())
}

struct Fixture {
    planes: Arc<Planes>,
    raw: Arc<Fake>,
    file: InMemoryCallRecordStorage,
    initial_file: Option<Vec<u8>>,
}

impl Fixture {
    fn new(registry: &Registry, letters: Vec<Letter>) -> Self {
        Self::with_marks(
            registry,
            letters,
            crate::private_content::PrivateContent::in_memory(),
        )
    }

    fn with_marks(
        registry: &Registry,
        letters: Vec<Letter>,
        marks: crate::private_content::PrivateContent,
    ) -> Self {
        let Trial { raw, worker, .. } = trial_with(letters);
        let mut planes = crate::isolated_test_planes(&Arc::new(HealthState::new()));
        Arc::get_mut(&mut planes.management)
            .unwrap()
            .abilities
            .ability_grants = Some(registry.store());
        planes.mail_address = Some(Arc::new(worker));
        planes.assigned_mail = Some(Config {
            machine: MachineId::parse(Registry::MACHINE).unwrap(),
            data_home: registry.home().to_owned(),
            clock: Some(NOW),
        });
        let file = InMemoryCallRecordStorage::new();
        planes.calls = Arc::new(CallRecords::open(Box::new(file.clone()), NOW));
        let initial_file = file.contents();
        planes.private_content = Arc::new(marks);
        planes.activity = cerebellum_core::activity::ActivityLog::in_memory();
        planes.routes.insert(HEAD, 1, head(A));
        Self {
            planes: Arc::new(planes),
            raw,
            file,
            initial_file,
        }
    }

    fn change(&self, change: impl FnOnce(&mut Mail)) {
        change(&mut self.raw.mail.lock().unwrap());
    }

    fn events(&self) -> Vec<Event> {
        std::mem::take(&mut self.raw.mail.lock().unwrap().events)
    }

    async fn call(&self, arguments: Json) -> Json {
        self.on(HEAD, arguments, "same-read-key").await
    }

    async fn on(&self, channel: u16, arguments: Json, key: &str) -> Json {
        let frame = request(channel, arguments, key);
        let (writer, mut rx) = tokio::sync::mpsc::channel(16);
        crate::handle_frame_for_test(frame, &writer, &self.planes)
            .await
            .unwrap();
        let reply = timeout(crate::test_support::HANG_GUARD, rx.recv())
            .await
            .unwrap()
            .unwrap();
        serde_json::from_slice(&reply.body).unwrap()
    }
}

fn request(channel: u16, arguments: Json, key: &str) -> Frame {
    Frame::build(
        FrameType::Request,
        crate::control_flags(),
        channel,
        1,
        u64::from(CORR.fetch_add(1, Ordering::Relaxed)),
        serde_json::to_vec(&json!({"name":"mail_apple","arguments":arguments,"call_key":key}))
            .unwrap(),
    )
    .unwrap()
}

fn list_args(revision: u64) -> Json {
    json!({"action":"list","assignment_id":ONE,"revision":revision.to_string()})
}

fn open_args(revision: u64, message_ref: &str) -> Json {
    json!({"action":"open","assignment_id":ONE,"revision":revision.to_string(),"message_ref":message_ref})
}

fn list_refs(reply: &Json) -> Vec<&str> {
    reply["structuredContent"]["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("expected a list, got code {}", reply["errorCode"]))
        .iter()
        .map(|row| row["message_ref"].as_str().unwrap())
        .collect()
}

fn refused(reply: &Json, code: &str) {
    assert_eq!(reply["errorCode"], code);
    assert!(reply.get("structuredContent").is_none());
}

#[cfg(mail_source_reviewed)]
#[tokio::test]
async fn served_mail_tool_checks_the_catalog_pin_before_reading() {
    let registry = first().await;
    let fixture = Fixture::new(&registry, vec![sample("a", 1, 10)]);
    let tool = crate::tool_provider::assigned_mail_definition();
    let pin = tool.schema_pin().encode().unwrap();
    for (schema_pin, expected) in [
        ("not-a-pin", FrameType::Error),
        (pin.as_str(), FrameType::Response),
    ] {
        let body = json!({"name":"mail_apple","arguments":list_args(2),"schema_pin":schema_pin});
        let frame = Frame::build(
            FrameType::Request,
            crate::control_flags(),
            HEAD,
            1,
            u64::from(CORR.fetch_add(1, Ordering::Relaxed)),
            serde_json::to_vec(&body).unwrap(),
        )
        .unwrap();
        let (writer, mut replies) = tokio::sync::mpsc::channel(16);
        crate::handle_frame_for_test(frame, &writer, &fixture.planes)
            .await
            .unwrap();
        let reply = timeout(crate::test_support::HANG_GUARD, replies.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.header.ty, expected);
        if expected == FrameType::Error {
            assert!(fixture.events().is_empty());
        } else {
            let result: Json = serde_json::from_slice(&reply.body).unwrap();
            assert_eq!(list_refs(&result).len(), 1);
        }
    }
}

fn edit(registry: &Registry, position: u64, rule: Json) {
    let mut changed = row(A, ONE, "a", ADDRESS, 3);
    changed["effective_ms"] = json!(2_500);
    changed["history"] =
        json!([{"revision":"2", "effective_ms":1700, "until_ms":2500, "rule":{"all_new":true}}]);
    changed["rule"] = rule;
    registry.replace(position, &[(A, 1, true)], &[(A, reply(position, changed))]);
}

#[tokio::test]
async fn dormant_authority_never_asks_mail() {
    for (limit, residence, disk, watch, machine) in [
        (2, "here", true, true, true),
        (1, "elsewhere", true, true, true),
        (1, "here", false, true, true),
        (1, "here", true, false, true),
        (1, "here", true, true, false),
    ] {
        let registry = Registry::with_authority(
            &[(A, 1, true)],
            &[(
                A,
                Registry::reply(1, limit, residence, 0, vec![row(A, ONE, "a", ADDRESS, 2)]),
            )],
            disk,
            machine.then_some(Registry::MACHINE),
        )
        .await;
        if !watch {
            registry.close();
        }
        let fixture = Fixture::new(&registry, vec![sample("a", 1, 10)]);
        refused(&fixture.call(list_args(2)).await, "source_unavailable");
        assert!(fixture.events().is_empty());
    }
}

#[tokio::test]
async fn a_fonsos_program_can_read_but_no_other_caller_can_even_look_up_an_assignment() {
    let registry = first().await;
    let fixture = Fixture::new(&registry, vec![sample("a", 1, 10)]);
    let mut worker = head(A);
    worker.scope.as_mut().unwrap().kind = ScopeKind::Worker;
    let mut flow = head(A);
    flow.call_mode = CallMode::Flow;
    flow.flow_id = Some("automation".into());
    let mut flow_program = program(&fixture.planes);
    flow_program.flow_id = Some("automation".into());
    let mut anonymous = head(A);
    anonymous.scope.as_mut().unwrap().attributes.agent_id = None;
    let mut paired = head(A);
    paired.paired_device = Some(cerebellum_core::identity::PairedDevice::App);
    let mut direct = route("other", None);
    direct.principal = Some(Principal::Direct);
    let calls = registry.calls();
    for (index, facts) in [
        worker,
        flow,
        flow_program,
        anonymous,
        paired,
        route("other", None),
        direct,
    ]
    .into_iter()
    .enumerate()
    {
        let channel = 20 + index as u16;
        fixture.planes.routes.insert(channel, 1, facts);
        let reply = fixture
            .on(channel, json!({"account":"untrusted"}), "same-read-key")
            .await;
        assert!(reply.get("structuredContent").is_none());
        assert_ne!(reply["errorCode"], "invalid_request");
        assert!(!reply.to_string().contains("untrusted"));
    }
    assert_eq!(registry.calls(), calls);
    assert!(fixture.events().is_empty());
    fixture
        .planes
        .routes
        .insert(40, 1, program(&fixture.planes));
    assert_eq!(
        list_refs(&fixture.on(40, list_args(2), "same-read-key").await).len(),
        1
    );
}

#[tokio::test]
async fn editing_a_rule_invalidates_both_the_page_and_its_references() {
    let registry = first().await;
    let fixture = Fixture::new(
        &registry,
        (1..=28)
            .map(|id| sample("a", id, 100 + id as i64))
            .collect(),
    );
    let page = fixture.call(list_args(2)).await;
    let refs = list_refs(&page);
    assert_eq!(refs.len(), 25);
    let cursor = page["structuredContent"]["next_cursor"].as_str().unwrap();
    let next = |revision: u64| {
        let mut args = list_args(revision);
        args["cursor"] = json!(cursor);
        args
    };
    let second = fixture.call(next(2)).await;
    assert_eq!(list_refs(&second).len(), 3);
    assert!(second["structuredContent"].get("next_cursor").is_none());
    let mut other_fields = next(2);
    other_fields["batch_ref"] = json!("other-group");
    refused(&fixture.call(other_fields).await, "invalid_cursor");
    fixture.events();

    edit(&registry, 2, json!({"subject_contains":"different"}));
    refused(&fixture.call(next(2)).await, "assignment_not_current");
    refused(
        &fixture.call(open_args(2, refs[0])).await,
        "assignment_not_current",
    );
    refused(&fixture.call(next(3)).await, "invalid_cursor");
    refused(
        &fixture.call(open_args(3, refs[0])).await,
        "message_unavailable",
    );
    assert!(fixture.events().is_empty());
    assert!(list_refs(&fixture.call(list_args(3)).await).is_empty());
}

#[tokio::test]
async fn open_refuses_removal_and_changed_header_even_if_it_still_matches() {
    let registry = first().await;
    let fixture = Fixture::new(&registry, vec![sample("a", 1, 10), sample("a", 2, 20)]);
    let page = fixture.call(list_args(2)).await;
    let refs = list_refs(&page);
    assert_eq!(refs.len(), 2);
    fixture.events();
    fixture.change(|mail| {
        mail.letters[0].headers =
            "From: Different <ada@example.com>\r\nTo: billing@example.com\r\nSubject: Hello";
        mail.letters[1].account = "b";
    });
    for key in refs {
        refused(
            &fixture.call(open_args(2, key)).await,
            "message_unavailable",
        );
    }
    assert!(!fixture
        .events()
        .iter()
        .any(|e| matches!(e, Event::Fact(_, Fact::Content | Fact::Source))));
}

#[tokio::test]
async fn a_reference_cannot_cross_owners_or_assignments() {
    let registry = Registry::new(
        &[(A, 1, true), (B, 1, true)],
        &[
            (
                A,
                Registry::reply(
                    1,
                    1,
                    "here",
                    0,
                    vec![
                        row(A, ONE, "a", ADDRESS, 2),
                        row(A, "another", "a", ADDRESS, 2),
                    ],
                ),
            ),
            (B, reply(1, row(B, TWO, "b", OTHER, 2))),
        ],
    )
    .await;
    let fixture = Fixture::new(&registry, vec![sample("a", 1, 10)]);
    let page = fixture.call(list_args(2)).await;
    let key = list_refs(&page)[0];
    fixture.planes.routes.insert(41, 1, head(B));
    fixture.events();
    let mut into_other = open_args(2, key);
    into_other["assignment_id"] = json!(TWO);
    refused(
        &fixture.on(41, into_other, "same-read-key").await,
        "message_unavailable",
    );
    refused(
        &fixture.on(41, open_args(2, key), "same-read-key").await,
        "assignment_not_current",
    );
    let mut into_other = open_args(2, key);
    into_other["assignment_id"] = json!("another");
    refused(&fixture.call(into_other).await, "message_unavailable");
    assert!(fixture.events().is_empty());
}

#[tokio::test]
async fn the_1001st_reference_evicts_only_the_oldest() {
    let registry = first().await;
    let fixture = Fixture::new(
        &registry,
        (1..=1_001)
            .map(|id| sample("a", id, 100 + id as i64))
            .collect(),
    );
    let mut args = list_args(2);
    let mut refs = Vec::new();
    loop {
        let page = fixture.call(args.clone()).await;
        refs.extend(list_refs(&page).into_iter().map(str::to_owned));
        let Some(next) = page["structuredContent"]["next_cursor"].as_str() else {
            break;
        };
        assert!(refs.len() <= 1_000);
        args["cursor"] = json!(next);
    }
    assert_eq!(refs.len(), 1_001);
    assert_eq!(
        refs.iter().collect::<std::collections::BTreeSet<_>>().len(),
        1_001
    );
    refused(
        &fixture.call(open_args(2, &refs[0])).await,
        "message_unavailable",
    );
    for key in [&refs[1], &refs[1_000]] {
        assert_eq!(
            fixture.call(open_args(2, key)).await["structuredContent"]["message_ref"],
            key.as_str()
        );
    }
}

#[tokio::test]
async fn a_confirmed_notice_selects_only_its_members_and_an_edit_ends_it() {
    let registry = first().await;
    let checker = setup(&registry, vec![sample("a", 1, 10)], 12_000);
    let checked = checker.task.check_now(ONE, 2, by()).await.unwrap();
    let file = &checked.file;
    let scope = file.scope(2);
    let Handoff::Proposed(new) = Progress::new(scope)
        .next_batch(scope, null_request(2), checked.observation(), 12_000)
        .unwrap()
    else {
        panic!("expected a batch");
    };
    let (
        progress,
        batches::Reply::Batch {
            batch_ref,
            position,
            ..
        },
    ) = new.commit(file).unwrap()
    else {
        panic!("expected a batch reply");
    };
    let accepted = batches::Request {
        accepted_position: Some(&position),
        ..null_request(2)
    };
    let Handoff::Proposed(confirm) = progress
        .next_batch(scope, accepted, checked.observation(), 12_000)
        .unwrap()
    else {
        panic!("expected a confirmation");
    };
    let (_, confirmed) = confirm.commit(file).unwrap();
    assert!(matches!(confirmed, batches::Reply::Nothing { .. }));
    drop(checker);

    let fixture = Fixture::new(&registry, vec![sample("a", 1, 10), sample("a", 2, 11)]);
    let mut request = list_args(2);
    request["batch_ref"] = json!(batch_ref);
    let result = fixture.call(request.clone()).await;
    assert_eq!(list_refs(&result).len(), 1);
    assert_eq!(
        result["structuredContent"]["messages"][0]["received_at_ms"],
        10_000
    );
    assert!(fixture
        .events()
        .iter()
        .all(|e| !matches!(e, Event::Fact(2, _))));
    edit(&registry, 2, json!({"all_new":true}));
    request["revision"] = json!("3");
    assert!(list_refs(&fixture.call(request).await).is_empty());
    assert!(fixture.events().is_empty());
}

#[tokio::test]
async fn exclusions_only_skip_checked_nonmatches_until_number_or_rule_changes() {
    let mut assignment = row(A, ONE, "a", ADDRESS, 2);
    assignment["rule"] = json!({"subject_contains":"Keep"});
    let registry = Registry::new(&[(A, 1, true)], &[(A, reply(1, assignment))]).await;
    let fixture = Fixture::new(
        &registry,
        (1..=201)
            .map(|id| sample("a", id, 100 + id as i64))
            .collect(),
    );
    fixture.change(|mail| {
        mail.letters[0].headers =
            "From: ada@example.com\r\nTo: billing@example.com\r\nSubject: Keep";
        mail.fact_overrides
            .insert((1, Fact::Subject), some_text("Keep"));
    });
    let first = fixture.call(list_args(2)).await;
    assert_eq!(list_refs(&first).len(), 1);
    let events = fixture.events();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Event::Fact(2..=201, Fact::Headers)))
            .count(),
        200
    );

    fixture.change(|mail| mail.letters[1].number = 202);
    let second = fixture.call(list_args(2)).await;
    assert_eq!(list_refs(&second).len(), 1);
    let events = fixture.events();
    assert!(events.contains(&Event::Fact(202, Fact::Headers)));
    assert!(!events.iter().any(|e| matches!(e, Event::Fact(2..=201, _))));

    edit(&registry, 2, json!({"all_new":true}));
    assert_eq!(list_refs(&fixture.call(list_args(3)).await).len(), 25);
    assert!(fixture
        .events()
        .iter()
        .any(|e| matches!(e, Event::Fact(3..=201, Fact::Headers))));
}

#[tokio::test]
async fn a_list_slice_with_no_progress_gets_the_remaining_call_budget() {
    let registry = first().await;
    let fixture = Fixture::new(&registry, vec![sample("a", 1, 10)]);
    fixture.change(|mail| {
        mail.scan_clock = Some(Instant::now());
        mail.hook = Some(Box::new(|event, mail| {
            if matches!(event, Event::Dates(_)) {
                *mail.scan_clock.as_mut().unwrap() += Duration::from_millis(3_500);
            }
            None
        }));
    });
    assert_eq!(list_refs(&fixture.call(list_args(2)).await).len(), 1);
    assert_eq!(
        fixture
            .events()
            .iter()
            .filter(|e| **e == Event::Fact(1, Fact::Headers))
            .count(),
        2
    );
}

#[tokio::test]
async fn unprovable_recipients_do_not_block_or_repeat_on_list() {
    let registry = first().await;
    let fixture = Fixture::new(
        &registry,
        std::iter::once(sample("a", 1, 10))
            .chain((2..=61).map(|id| Letter {
                headers: "From: ada@example.com\r\nTo: undisclosed-recipients:;\r\nSubject: Hello",
                ..sample("a", id, 10 + id as i64)
            }))
            .collect(),
    );
    assert_eq!(list_refs(&fixture.call(list_args(2)).await).len(), 1);
    assert_eq!(
        fixture
            .events()
            .iter()
            .filter(|e| matches!(e, Event::Fact(2..=61, Fact::Headers)))
            .count(),
        60
    );
    assert_eq!(list_refs(&fixture.call(list_args(2)).await).len(), 1);
    assert!(!fixture
        .events()
        .iter()
        .any(|e| matches!(e, Event::Fact(2..=61, _))));
}

#[tokio::test]
async fn changing_junk_status_does_not_need_a_new_number_or_rule() {
    let registry = first().await;
    let fixture = Fixture::new(
        &registry,
        vec![Letter {
            junk: true,
            ..sample("a", 1, 10)
        }],
    );
    assert!(list_refs(&fixture.call(list_args(2)).await).is_empty());
    fixture.change(|mail| mail.letters[0].junk = false);
    assert_eq!(list_refs(&fixture.call(list_args(2)).await).len(), 1);
}

#[tokio::test]
async fn list_matches_the_full_subject_but_shows_only_a_bounded_prefix() {
    let subject = format!("{}needle", "ñ".repeat(9_000));
    let headers = Box::leak(
        format!("From: ada@example.com\r\nTo: billing@example.com\r\nSubject: {subject}")
            .into_boxed_str(),
    );
    let mut assignment = row(A, ONE, "a", ADDRESS, 2);
    assignment["rule"] = json!({"subject_contains":"needle"});
    let registry = Registry::new(&[(A, 1, true)], &[(A, reply(1, assignment))]).await;
    let fixture = Fixture::new(
        &registry,
        vec![Letter {
            headers,
            ..sample("a", 1, 10)
        }],
    );
    fixture.change(|mail| {
        mail.fact_overrides
            .insert((1, Fact::Subject), Value::Text(Some(subject.clone())));
    });
    let page = fixture.call(list_args(2)).await;
    assert_eq!(list_refs(&page).len(), 1);
    let shown = page["structuredContent"]["messages"][0]["subject"]
        .as_str()
        .unwrap();
    let prefix = shown.strip_suffix('…').unwrap();
    assert!(subject.starts_with(prefix));
    assert!(shown.len() <= cerebellum_ability::caps::FREE_TEXT_BYTES);
    assert!(!shown.contains("needle"));
}

#[tokio::test]
async fn open_caps_a_megabyte_and_decodes_non_utf8_message_source() {
    static LARGE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let big = LARGE.get_or_init(|| "ñ".repeat(512 * 1_024));
    let registry = first().await;
    let fixture = Fixture::new(&registry, vec![
        Letter { source: None, content: Some(big), size: 1024 * 1024, ..sample("a", 1, 10) },
        Letter { source: Some("Content-Type: text/plain; charset=windows-1252\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nQuote: =93yes=94 and =80"), ..sample("a", 2, 20) },
    ]);
    let page = fixture.call(list_args(2)).await;
    let refs = list_refs(&page);
    let odd = fixture.call(open_args(2, refs[0])).await;
    assert_eq!(odd["structuredContent"]["text"], "Quote: “yes” and €");
    let big = fixture.call(open_args(2, refs[1])).await;
    assert_eq!(big["structuredContent"]["text_shortened"], true);
    let text = big["structuredContent"]["text"].as_str().unwrap();
    assert!(!text.is_empty() && text.len() <= cerebellum_ability::caps::BODY_BYTES);
    assert!(text.chars().all(|c| c == 'ñ'));
}

#[tokio::test]
async fn a_failed_private_mark_withholds_the_entire_reply() {
    let registry = first().await;
    let parent = registry.home().join("marks-location");
    std::fs::write(&parent, "not a directory").unwrap();
    let mark_path = parent.join("private-content.json");
    let marks = crate::private_content::PrivateContent::open(mark_path);
    let fixture = Fixture::with_marks(&registry, vec![sample("a", 1, 10)], marks);
    refused(&fixture.call(list_args(2)).await, "source_unavailable");
    assert!(fixture.events().contains(&Event::Fact(1, Fact::Headers)));
    assert!(fixture.file.contents() == fixture.initial_file);
}

fn hold_read(
    fixture: &Fixture,
    fact: Fact,
) -> (oneshot::Receiver<()>, std::sync::mpsc::Sender<()>) {
    let (enter, entered) = oneshot::channel();
    let (release, proceed) = std::sync::mpsc::channel();
    let mut enter = Some(enter);
    fixture.change(|mail| {
        mail.hook = Some(Box::new(move |event, _| {
            if *event == Event::Fact(1, fact) {
                if let Some(enter) = enter.take() {
                    let _ = enter.send(());
                    let _ = proceed.recv_timeout(crate::test_support::HANG_GUARD);
                }
            }
            None
        }))
    });
    (entered, release)
}

fn hold_queue(planes: &Planes) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
    let (enter, entered) = oneshot::channel();
    let (release, proceed) = oneshot::channel();
    let barrier = std::sync::Mutex::new(Some((enter, proceed)));
    *planes.egress_deadlines.stored_test_barrier.lock().unwrap() = Some(Arc::new(move |_| {
        let pair = barrier.lock().unwrap().take();
        Box::pin(async move {
            if let Some((enter, proceed)) = pair {
                let _ = enter.send(());
                let _ = proceed.await;
            }
        })
    }));
    (entered, release)
}

fn start(
    planes: &Arc<Planes>,
    frame: Frame,
    writer: &tokio::sync::mpsc::Sender<Frame>,
) -> tokio::task::JoinHandle<()> {
    let planes = Arc::clone(planes);
    let writer = writer.clone();
    tokio::spawn(async move {
        let _ = crate::handle_frame_for_test(frame, &writer, &planes).await;
    })
}

async fn done<T>(receive: impl std::future::Future<Output = T>) -> T {
    timeout(crate::test_support::HANG_GUARD, receive)
        .await
        .expect("wire fixture stalled")
}

async fn cancel(planes: &Planes, frame: &Frame, writer: &tokio::sync::mpsc::Sender<Frame>) {
    let header = &frame.header;
    let stop = Frame::build(
        FrameType::Cancel,
        crate::control_flags(),
        header.channel,
        header.epoch,
        header.corr,
        vec![],
    )
    .unwrap();
    crate::handle_frame_for_test(stop, writer, planes)
        .await
        .unwrap();
}

fn change_authority(registry: &Registry, change: &str) {
    match change {
        "edit" => edit(registry, 2, json!({"all_new":true})),
        "limit" => registry.replace(
            2,
            &[(A, 2, false)],
            &[(
                A,
                Registry::reply(2, 2, "here", 0, vec![row(A, ONE, "a", ADDRESS, 2)]),
            )],
        ),
        "move" => registry.replace(
            2,
            &[(A, 1, true)],
            &[(
                A,
                Registry::reply(2, 1, "elsewhere", 1, vec![row(A, ONE, "a", ADDRESS, 2)]),
            )],
        ),
        "watch" => registry.close(),
        "other" => registry.replace(
            2,
            &[(A, 1, true), (B, 1, true)],
            &[
                (A, reply(2, row(A, ONE, "a", ADDRESS, 2))),
                (B, reply(2, row(B, TWO, "b", OTHER, 2))),
            ],
        ),
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn mail_and_counts_cross_neither_a_changed_authority_read_nor_a_stale_queue_fence() {
    for boundary in ["after_mail", "at_queue"] {
        for change in ["edit", "limit", "move", "watch", "other"] {
            let registry = first().await;
            let fixture = Fixture::new(&registry, vec![sample("a", 1, 10)]);
            let (writer, mut rx) = tokio::sync::mpsc::channel(16);
            let call = request(HEAD, list_args(2), "queue-test");
            let task = if boundary == "after_mail" {
                let (entered, release) = hold_read(&fixture, Fact::Headers);
                let task = start(&fixture.planes, call, &writer);
                done(entered).await.unwrap();
                change_authority(&registry, change);
                let _ = release.send(());
                task
            } else {
                let (entered, release) = hold_queue(&fixture.planes);
                let task = start(&fixture.planes, call, &writer);
                done(entered).await.unwrap();
                change_authority(&registry, change);
                let _ = release.send(());
                task
            };
            done(task).await.unwrap();
            let body: Json = serde_json::from_slice(&done(rx.recv()).await.unwrap().body).unwrap();
            if change == "other" {
                assert_eq!(list_refs(&body).len(), 1, "{boundary}");
            } else {
                refused(&body, "source_unavailable");
                assert!(!body.to_string().contains("ada@example.com"));
            }
        }
    }
}

#[tokio::test]
async fn a_cancelled_tool_stops_waiting_for_mail_and_stops_at_the_final_queue() {
    let registry = first().await;
    let fixture = Fixture::new(&registry, vec![sample("a", 1, 10)]);
    let (writer, mut rx) = tokio::sync::mpsc::channel(16);
    let (entered, release) = hold_read(&fixture, Fact::Headers);
    let during = request(HEAD, list_args(2), "stopped-inside-mail");
    let running = start(&fixture.planes, during.clone(), &writer);
    done(entered).await.unwrap();
    let before = request(HEAD, list_args(2), "stopped-before-mail");
    let checked = registry.calls().1;
    let waiting = start(&fixture.planes, before.clone(), &writer);
    done(async {
        while registry.calls().1 == checked {
            tokio::task::yield_now().await;
        }
    })
    .await;
    cancel(&fixture.planes, &before, &writer).await;
    cancel(&fixture.planes, &during, &writer).await;
    release.send(()).unwrap();
    done(waiting).await.unwrap();
    done(running).await.unwrap();
    for _ in 0..2 {
        let body: Json = serde_json::from_slice(&done(rx.recv()).await.unwrap().body).unwrap();
        assert!(body.get("structuredContent").is_none());
    }
    let (entered, release) = hold_queue(&fixture.planes);
    let after = request(HEAD, list_args(2), "stopped-after-mail");
    let queued = start(&fixture.planes, after.clone(), &writer);
    done(entered).await.unwrap();
    cancel(&fixture.planes, &after, &writer).await;
    let _ = release.send(());
    done(queued).await.unwrap();
    let body: Json = serde_json::from_slice(&done(rx.recv()).await.unwrap().body).unwrap();
    assert!(body.get("structuredContent").is_none());
    assert!(!body.to_string().contains("ada@example.com"));
}

#[tokio::test]
async fn a_lost_connection_does_not_leave_private_content_for_a_repeated_key() {
    const PLANTED: &str = "private-body-4267";
    let registry = first().await;
    let mark_path = registry.home().join("private-content").join("marks.json");
    std::fs::create_dir(mark_path.parent().unwrap()).unwrap();
    let marks = crate::private_content::PrivateContent::open(mark_path.clone());
    let fixture = Fixture::with_marks(
        &registry,
        vec![Letter {
            source: None,
            content: Some(PLANTED),
            ..sample("a", 1, 10)
        }],
        marks,
    );
    let page = fixture.call(list_args(2)).await;
    let key = list_refs(&page)[0];
    let args = open_args(2, key);
    fixture.events();

    let (enter, release) = hold_queue(&fixture.planes);
    let (writer, rx) = tokio::sync::mpsc::channel(8);
    let active = start(
        &fixture.planes,
        request(HEAD, args.clone(), "same-read-key"),
        &writer,
    );
    done(enter).await.unwrap();
    drop(rx);
    let _ = release.send(());
    done(active).await.unwrap();
    assert!(fixture.events().contains(&Event::Fact(1, Fact::Content)));

    fixture.change(|mail| mail.letters[0].content = Some("read-again-with-new-content"));
    let again = fixture.call(args).await;
    assert_eq!(
        again["structuredContent"]["text"],
        "read-again-with-new-content"
    );
    assert!(fixture.events().contains(&Event::Fact(1, Fact::Content)));
    assert!(fixture.file.contents() == fixture.initial_file);
    assert!(fixture
        .planes
        .activity
        .flush(crate::test_support::HANG_GUARD));
    let activity = fixture.planes.activity.lines();
    assert!(activity.contains(A) && activity.contains("open") && activity.contains("list"));
    assert!(activity.contains("\"items\":1"));
    let data = std::fs::read_to_string(mark_path).unwrap();
    assert!(data.contains("desktop_app"));
    for private in [
        PLANTED,
        "read-again-with-new-content",
        ADDRESS,
        "ada@example.com",
        "Hello",
        "all_new",
    ] {
        assert!(!activity.contains(private));
        assert!(!data.contains(private));
    }
}
