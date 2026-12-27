//! Wire admission and the content-bearing reply boundary, without live apps.

use crate::*;
use private_content::{PrivateContent, ReplyPlane, Retention, Source};
use std::future::Future;
use subc_protocol::scope::{ParentState, ScopeAttributes, ScopeKind, ScopeParent, ScopeStamp};
use subc_protocol::{Principal, RouteTarget};
use test_support::HANG_GUARD;

const FIXTURE_AGENT: &str = "fixture-agent";
const DAY: u64 = 24 * 60 * 60 * 1000;
pub(crate) const EMPTY_V4_MARKS: &str = r#"{"version":4,"heads":{},"runs":{},"sessions":[]}"#;
pub(crate) const FRESH_AND_V4: [Option<&str>; 2] = [None, Some(EMPTY_V4_MARKS)];

pub(crate) fn store_cases<T: Copy>(
    cases: impl IntoIterator<Item = T>,
) -> impl Iterator<Item = (Option<&'static str>, T)> {
    cases.into_iter().flat_map(|case| {
        [
            None,
            Some(r#"{"version":1,"scopes":{}}"#),
            Some(r#"{"version":2,"heads":{},"runs":{}}"#),
            Some(r#"{"version":3,"heads":{},"runs":{}}"#),
            Some(EMPTY_V4_MARKS),
        ]
        .into_iter()
        .map(move |seed| (seed, case))
    })
}

#[path = "private_content_recorder.rs"]
mod recorder;
#[path = "private_content_rollback_vectors.rs"]
mod rollback_vectors;

fn principal(module: &str) -> Option<Principal> {
    Some(Principal::Reserved {
        module_id: module.into(),
    })
}

fn facts(module: &str) -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        &subc_protocol::BindIdentity::new("fixture", "conversation"),
        principal(module),
        None,
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    )
}

fn scoped(scope: &str, kind: ScopeKind) -> AcceptedBindFacts {
    facts("prefrontal").with_scope(Some(
        ScopeStamp::new(principal("prefrontal").unwrap(), scope, 1, kind)
            .with_owner_authorized(true)
            .with_attributes(
                ScopeAttributes::new()
                    .with_agent_id(Some(FIXTURE_AGENT.into()))
                    .with_delegates(true),
            ),
    ))
}

pub(crate) fn exact_scope(stamp: &ScopeStamp) -> ScopeParent {
    ScopeParent::new(stamp.owner.clone(), &stamp.scope_ref, stamp.scope_epoch)
}

pub(crate) fn bind_tool_scope(stamp: &ScopeStamp) -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        &subc_protocol::BindIdentity::new("test", &stamp.scope_ref),
        Some(stamp.owner.clone()),
        None,
        None,
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
    .with_scope(Some(stamp.clone()))
}

pub(crate) fn head_stamp(scope: &str, agent: &str) -> ScopeStamp {
    ScopeStamp::new(principal("prefrontal").unwrap(), scope, 1, ScopeKind::Head)
        .with_owner_authorized(true)
        .with_attributes(ScopeAttributes::new().with_agent_id(Some(agent.into())))
}

pub(crate) fn program_stamp(scope: &str, agent: &str, parent: &ScopeStamp) -> ScopeStamp {
    ScopeStamp::new(
        principal("prefrontal").unwrap(),
        scope,
        1,
        ScopeKind::Ephemeral,
    )
    .with_owner_authorized(true)
    .with_attributes(
        ScopeAttributes::new()
            .with_agent_id(Some(agent.into()))
            .with_run_id(Some(scope.into())),
    )
    .with_parent(Some(exact_scope(parent)))
    .with_parent_state(Some(ParentState::Linked))
}

fn run(planes: &Planes, scope: &str, channel: u16) -> AcceptedBindFacts {
    let head = scoped("head", ScopeKind::Head);
    planes.routes.insert(1, 1, head.clone());
    let stamp = program_stamp(scope, FIXTURE_AGENT, head.scope.as_ref().unwrap());
    let mut run = facts("basal")
        .with_scope(Some(stamp))
        .with_codemode_head(&head);
    run.call_mode = subc_protocol::call_mode::CallMode::Codemode;
    planes.routes.insert(channel, 1, run.clone());
    run
}

fn request(channel: u16, body: Value) -> Frame {
    Frame::build(
        FrameType::Request,
        control_flags(),
        channel,
        if channel == 0 { 0 } else { 1 },
        1,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}

async fn wire(planes: &Planes, caller: AcceptedBindFacts, body: Value) -> (FrameType, Value) {
    let frame = wire_frame(planes, caller, body).await;
    (
        frame.header.ty,
        serde_json::from_slice(&frame.body).unwrap(),
    )
}

async fn wire_frame(planes: &Planes, caller: AcceptedBindFacts, body: Value) -> Frame {
    planes.routes.insert(8, 1, caller);
    let (tx, mut rx) = mpsc::channel(8);
    tokio::time::timeout(HANG_GUARD, async {
        handle_route_request(request(8, body), &tx, planes)
            .await
            .unwrap();
        rx.recv().await.unwrap()
    })
    .await
    .expect("broker route did not reply")
}

fn scope_params(scope: &ScopeParent, parent: Option<&ScopeParent>) -> Value {
    let mut params = json!({"scope":scope});
    if let Some(parent) = parent {
        params["parent_scope"] = json!(parent);
    }
    params
}

pub(crate) struct Supervisor<'a> {
    planes: &'a Planes,
    _tx: mpsc::Sender<Frame>,
    rx: mpsc::Receiver<Frame>,
}

impl<'a> Supervisor<'a> {
    pub(crate) fn connect(planes: &'a Planes) -> Self {
        let (tx, rx) = mpsc::channel(8);
        assert!(planes.scopes.control.connect(&tx));
        Self {
            planes,
            _tx: tx,
            rx,
        }
    }

    pub(crate) async fn describe(&mut self, tuple: &ScopeParent) -> u64 {
        let frame = tokio::time::timeout(HANG_GUARD, self.rx.recv())
            .await
            .expect("broker did not send scope.describe")
            .unwrap();
        assert_eq!(
            (frame.header.ty, frame.header.channel),
            (FrameType::Request, 0)
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&frame.body).unwrap(),
            json!({"op":"scope.describe","owner":tuple.owner,"ref":tuple.scope_ref}),
        );
        frame.header.corr
    }

    pub(crate) fn assert_idle(&mut self) {
        assert!(self.rx.try_recv().is_err(), "unexpected supervisor request");
        assert_eq!(self.planes.scopes.control.outstanding(), 0);
    }

    pub(crate) async fn run<T: std::fmt::Debug>(
        &mut self,
        describes: &[(ScopeParent, Option<&ScopeStamp>)],
        call: impl Future<Output = T>,
    ) -> T {
        let result = tokio::time::timeout(HANG_GUARD, async {
            let answers = async {
                for (tuple, stamp) in describes {
                    let corr = self.describe(tuple).await;
                    let mut answer = json!({
                        "op":"scope.describe", "status":"not_live", "daemon_incarnation":"test-daemon",
                        "owner_synced":true, "owner_configured":true,
                    });
                    if let Some(stamp) = stamp {
                        answer["status"] = json!("live");
                        answer["scope_epoch"] = json!(stamp.scope_epoch);
                        answer["scope"] = json!(stamp);
                    }
                    assert!(self.planes.scopes.control.deliver(
                        corr,
                        scope_watch::ControlAnswer::Response(answer),
                    ));
                }
            };
            tokio::pin!(answers, call);
            tokio::select! {
                biased;
                () = &mut answers => call.await,
                premature = &mut call => panic!("broker replied before describing {describes:?}: {premature:?}"),
            }
        })
        .await
        .expect("broker did not finish its scope lookup");
        self.assert_idle();
        result
    }

    async fn live<T: std::fmt::Debug>(
        &mut self,
        scope: &ScopeStamp,
        parent: Option<&ScopeStamp>,
        call: impl Future<Output = T>,
    ) -> T {
        let describes: Vec<_> = std::iter::once(scope)
            .chain(parent)
            .map(|stamp| (exact_scope(stamp), Some(stamp)))
            .collect();
        self.run(&describes, call).await
    }
}

pub(crate) async fn query(planes: &Planes, scope: &str) -> Value {
    // Reply fixtures sometimes bind their head. Script the supervisor with
    // that fixture's agent and epoch rather than inventing a conflicting stamp.
    let mut heads = planes
        .routes
        .scope_stamps_for_test()
        .into_iter()
        .filter(|stamp| {
            stamp.scope_ref == scope
                && stamp.owner == principal("prefrontal").unwrap()
                && stamp.kind == ScopeKind::Head
                && stamp.owner_authorized
                && stamp
                    .attributes
                    .agent_id
                    .as_ref()
                    .is_some_and(|id| !id.is_empty())
        });
    let head = heads
        .next()
        .unwrap_or_else(|| head_stamp(scope, FIXTURE_AGENT));
    assert!(heads.all(|stamp| exact_scope(&stamp) == exact_scope(&head)
        && stamp.attributes.agent_id == head.attributes.agent_id));
    query_scopes(planes, &head, None).await
}

pub(crate) async fn query_scopes(
    planes: &Planes,
    scope: &ScopeStamp,
    parent: Option<&ScopeStamp>,
) -> Value {
    let mut planes = planes.clone();
    planes.scopes = Arc::new(scope_watch::ScopeRevocation::default());
    let tuple = exact_scope(scope);
    let parent_tuple = parent.map(exact_scope);
    // Boxed: a test that asks many times would otherwise hold every call's state in its
    // own frame, and an unoptimized build then needs more stack than a test thread has.
    Box::pin(Supervisor::connect(&planes).live(
        scope,
        parent,
        query_wire(&planes, &tuple, parent_tuple.as_ref()),
    ))
    .await
}

pub(crate) async fn query_wire(
    planes: &Planes,
    scope: &ScopeParent,
    parent: Option<&ScopeParent>,
) -> Value {
    let (ty, reply) = wire(
        planes,
        facts("broca"),
        json!({"method":private_content::QUERY,"params":scope_params(scope, parent)}),
    )
    .await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    reply
}

async fn reply(planes: &Planes, facts: &AcceptedBindFacts, plane: ReplyPlane, payload: Value) {
    let (tx, mut rx) = mpsc::channel(1);
    Box::pin(private_content::send_reply(
        planes,
        facts,
        plane,
        &tx,
        (PROTOCOL_VERSION, 2, 1, 1),
        payload.clone(),
    ))
    .await
    .unwrap();
    let frame = rx.recv().await.unwrap();
    assert_eq!(frame.header.ty, FrameType::Response);
    assert_eq!(
        serde_json::from_slice::<Value>(&frame.body).unwrap(),
        payload
    );
}

#[tokio::test]
async fn person_browser_content_marks_before_reply() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    let facts = scoped("person", ScopeKind::Head);
    let (tx, mut rx) = mpsc::channel(1);
    tx.send(request(2, json!({}))).await.unwrap();
    let send = private_content::send_reply(
        &planes,
        &facts,
        ReplyPlane::PersonBrowser,
        &tx,
        (PROTOCOL_VERSION, 2, 1, 1),
        json!({"state_text":"private page", "outcome":"ok"}),
    );
    tokio::pin!(send);
    tokio::select! {
        biased;
        _ = &mut send => panic!("the reply queue is full"),
        answer = query(&planes, "person") => assert_eq!(answer, json!({"private_content":true,"sources":["person_browser"]})),
    }
    rx.recv().await.unwrap();
    send.await.unwrap();
    assert!(rx.recv().await.is_some());
}

macro_rules! person_metadata_test {
    ($name:ident, $action:literal, $payload:expr) => {
        #[tokio::test]
        async fn $name() {
            let planes = isolated_test_planes(&Arc::new(HealthState::new()));
            let payload = $payload;
            browser::validate_user_browser_result($action, &payload).unwrap();
            reply(
                &planes,
                &scoped($action, ScopeKind::Head),
                ReplyPlane::PersonBrowser,
                payload,
            )
            .await;
            assert_eq!(query(&planes, $action).await["private_content"], false);
        }
    };
}

person_metadata_test!(
    person_status_metadata_does_not_mark,
    "status",
    json!({"browser":"user","outcome":"ok","connected":true,"connection_epoch":1,
        "tabs":[{"tab":"opaque-tab","claim":"unclaimed_handed","site":"example.com","interaction_epoch":1}]})
);
person_metadata_test!(
    person_open_tab_metadata_does_not_mark,
    "open_tab",
    json!({"browser":"user","outcome":"ok","tab":"opaque-tab","interaction_epoch":1,"input_dispatched":true})
);
person_metadata_test!(
    person_claim_tab_metadata_does_not_mark,
    "claim_tab",
    json!({"browser":"user","outcome":"ok","tab":"opaque-tab","interaction_epoch":1})
);
person_metadata_test!(
    person_open_grant_metadata_does_not_mark,
    "open_grant",
    json!({"browser":"user","outcome":"ok","origin":"https://requested.example"})
);
person_metadata_test!(
    person_action_report_kind_does_not_mark,
    "click",
    json!({"browser":"user","outcome":"ok","input_dispatched":true,"state_report":"diff"})
);

macro_rules! person_content_test {
    ($name:ident, $action:literal, $payload:expr) => {
        #[tokio::test]
        async fn $name() {
            let planes = isolated_test_planes(&Arc::new(HealthState::new()));
            let payload = $payload;
            browser::validate_user_browser_result($action, &payload).unwrap();
            reply(
                &planes,
                &scoped($action, ScopeKind::Head),
                ReplyPlane::PersonBrowser,
                payload,
            )
            .await;
            assert_eq!(
                query(&planes, $action).await["sources"],
                json!(["person_browser"])
            );
        }
    };
}

person_content_test!(
    person_navigate_read_page_marks,
    "navigate",
    json!({"browser":"user","outcome":"ok","tab":"opaque-tab","interaction_epoch":1,
        "read_page":{"browser":"user","outcome":"ok","state_text":"private landing page"}})
);
person_content_test!(
    person_snapshot_marks,
    "snapshot",
    json!({"browser":"user","outcome":"ok","state_text":"private page"})
);
person_content_test!(
    person_action_report_text_marks,
    "click",
    json!({"browser":"user","outcome":"ok","input_dispatched":true,
        "state_report":"diff","state_text":"+ heading private page text"})
);
person_content_test!(
    person_screenshot_marks,
    "screenshot",
    json!({"browser":"user","outcome":"ok","image":{"mime":"image/png","data_b64":"cGl4ZWxz","width_px":1,"height_px":1}})
);

#[tokio::test]
async fn select_reply_fields_mark_person_heads_and_signed_in_own_profiles() {
    for (index, payload) in [
        json!({"value":"private option"}),
        json!({"value":""}),
        json!({"selectedIndex":-1}),
        json!({"selectedIndex":0}),
        json!({"read_page":{"value":""}}),
        json!({"read_page":{"selectedIndex":0}}),
    ]
    .into_iter()
    .enumerate()
    {
        let planes = isolated_test_planes(&Arc::new(HealthState::new()));
        let facts = run(&planes, &format!("select-run-{index}"), 2);
        reply(&planes, &facts, ReplyPlane::PersonBrowser, payload.clone()).await;
        assert_eq!(
            query(&planes, "head").await["sources"],
            json!(["person_browser"])
        );

        let planes = isolated_test_planes(&Arc::new(HealthState::new()));
        planes
            .signed_in
            .initialize_profile("fixture-agent", "default", "uuid", true)
            .unwrap();
        planes
            .signed_in
            .record("fixture-agent", "default", "https://accounts.example.com")
            .unwrap();
        reply(
            &planes,
            &scoped("own-select", ScopeKind::Head),
            ReplyPlane::OwnBrowser,
            payload,
        )
        .await;
        assert_eq!(
            query(&planes, "own-select").await["sources"],
            json!(["signed_in_site"])
        );
    }
}

#[tokio::test]
async fn wait_status_without_page_content_never_marks() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    planes
        .signed_in
        .initialize_profile("fixture-agent", "default", "uuid", true)
        .unwrap();
    planes
        .signed_in
        .record("fixture-agent", "default", "https://accounts.example.com")
        .unwrap();
    for status in ["matched", "timed_out"] {
        for payload in [json!({"wait":status}), json!({"read_page":{"wait":status}})] {
            for plane in [ReplyPlane::PersonBrowser, ReplyPlane::OwnBrowser] {
                reply(
                    &planes,
                    &scoped("wait-only", ScopeKind::Head),
                    plane,
                    payload.clone(),
                )
                .await;
                assert_eq!(query(&planes, "wait-only").await["private_content"], false);
            }
        }
    }
}

fn schema_content_probes(
    schema: &Value,
    path: Vec<String>,
    probes: &mut Vec<(Vec<String>, Value)>,
) {
    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        assert_eq!(
            schema["additionalProperties"], false,
            "open result object at {path:?}"
        );
        for (name, child) in properties {
            let mut child_path = path.clone();
            child_path.push(name.clone());
            schema_content_probes(child, child_path, probes);
        }
    } else if let Some(items) = schema.get("items") {
        let mut child_path = path.clone();
        child_path.push("[]".into());
        schema_content_probes(items, child_path, probes);
    } else if let Some(ty) = schema.get("type") {
        let normalized = path
            .iter()
            .filter(|part| part.as_str() != "read_page")
            .cloned()
            .collect::<Vec<_>>()
            .join(".");
        if !private_content::BROWSER_METADATA_FIELDS.contains(&normalized.as_str()) {
            let sample = if ty == "boolean" {
                json!(true)
            } else if ty == "integer" || ty == "number" {
                json!(1)
            } else {
                json!("schema privacy probe")
            };
            probes.push((path.clone(), sample));
        }
    }
    for union in ["anyOf", "oneOf", "allOf"] {
        if let Some(branches) = schema.get(union).and_then(Value::as_array) {
            for branch in branches {
                schema_content_probes(branch, path.clone(), probes);
            }
        }
    }
}

fn probe_payload(path: &[String], sample: Value) -> Value {
    let Some((first, rest)) = path.split_first() else {
        return sample;
    };
    if first == "[]" {
        return json!([probe_payload(rest, sample)]);
    }
    let mut object = serde_json::Map::new();
    object.insert(first.clone(), probe_payload(rest, sample));
    Value::Object(object)
}

/// Sends one probe reply per schema leaf that is not reviewed metadata and
/// returns the probed paths together with those whose probe did not mark.
async fn unmarked_schema_fields(schema: &Value) -> (Vec<Vec<String>>, Vec<Vec<String>>) {
    let mut probes = Vec::new();
    schema_content_probes(schema, Vec::new(), &mut probes);
    let probed = probes.iter().map(|(path, _)| path.clone()).collect();
    let mut missing = Vec::new();
    for (path, sample) in probes {
        let planes = isolated_test_planes(&Arc::new(HealthState::new()));
        reply(
            &planes,
            &scoped("schema-probe", ScopeKind::Head),
            ReplyPlane::PersonBrowser,
            probe_payload(&path, sample),
        )
        .await;
        if query(&planes, "schema-probe").await["private_content"] != true {
            missing.push(path);
        }
    }
    (probed, missing)
}

#[tokio::test]
async fn person_result_schema_has_no_unmarked_content_fields() {
    let mut probed = std::collections::BTreeSet::new();
    for action in budgets::USER_BROWSER_ACTIONS {
        let schema = browser::user_browser_result_schema(action.action);
        let (paths, missing) = unmarked_schema_fields(&schema).await;
        assert!(
            missing.is_empty(),
            "unmarked fields in {action:?}: {missing:?}"
        );
        probed.extend(paths.into_iter().map(|path| path.join(".")));
    }
    // The walk must reach the known content fields, or it proves nothing.
    for known in [
        "state_text",
        "value",
        "selectedIndex",
        "image.data_b64",
        "read_page.state_text",
        "read_page.value",
        "read_page.selectedIndex",
        "read_page.image.data_b64",
    ] {
        assert!(probed.contains(known), "{known} was not probed: {probed:?}");
    }
}

#[tokio::test]
async fn person_schema_guard_rejects_a_planted_title_field() {
    let mut schema = browser::user_browser_result_schema("status");
    schema["properties"]["tabs"]["items"]["properties"]["title"] = json!({"type":"string"});
    assert_eq!(
        unmarked_schema_fields(&schema).await.1,
        vec![vec!["tabs".to_owned(), "[]".to_owned(), "title".to_owned()]]
    );
}

#[tokio::test]
async fn desktop_content_marks_even_on_refused_input() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    reply(
        &planes,
        &scoped("desktop", ScopeKind::Head),
        ReplyPlane::DesktopApp,
        json!({"outcome":"state_changed_by_person", "state_text":"changed app"}),
    )
    .await;
    assert_eq!(
        query(&planes, "desktop").await,
        json!({"private_content":true,"sources":["desktop_app"]})
    );
}

#[tokio::test]
async fn profile_login_marks_even_unrelated_public_pages() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    let facts = scoped("site", ScopeKind::Head);
    planes
        .signed_in
        .initialize_profile("fixture-agent", "default", "uuid", true)
        .unwrap();
    planes
        .signed_in
        .record("fixture-agent", "default", "https://accounts.example.com")
        .unwrap();
    reply(
        &planes,
        &facts,
        ReplyPlane::OwnBrowser,
        json!({"state_text":"private site", "source_origin":"http://www.example.com:8080"}),
    )
    .await;
    assert_eq!(
        query(&planes, "site").await,
        json!({"private_content":true,"sources":["signed_in_site"]})
    );
    reply(
        &planes,
        &scoped("public", ScopeKind::Head),
        ReplyPlane::OwnBrowser,
        json!({"state_text":"public page", "source_origin":"https://public.example.org/article?q=1"}),
    )
    .await;
    assert_eq!(
        query(&planes, "public").await["sources"],
        json!(["signed_in_site"])
    );
    let mut empty = scoped("empty-profile", ScopeKind::Head);
    empty.identity.agent_project_id = "empty-agent".into();
    planes
        .signed_in
        .initialize_profile("empty-agent", "default", "empty", true)
        .unwrap();
    reply(
        &planes,
        &empty,
        ReplyPlane::OwnBrowser,
        json!({"state_text":"public page"}),
    )
    .await;
    assert_eq!(
        query(&planes, "empty-profile").await["private_content"],
        false
    );
}

#[tokio::test]
async fn unreadable_login_history_marks_own_content() {
    let scratch = Scratch::new();
    let path = scratch.0.join("signed-in.json");
    std::fs::write(&path, "corrupt login history").unwrap();
    let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
    planes.signed_in = Arc::new(browser_signed_in::SignedInDomains::open(path));
    reply(
        &planes,
        &scoped("unreadable-logins", ScopeKind::Head),
        ReplyPlane::OwnBrowser,
        json!({"state_text":"public page", "source_origin":"https://example.org"}),
    )
    .await;
    assert_eq!(
        query(&planes, "unreadable-logins").await["sources"],
        json!(["signed_in_site"])
    );
}

#[tokio::test]
async fn content_free_refusals_do_not_mark_a_known_live_scope() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    for plane in [ReplyPlane::PersonBrowser, ReplyPlane::OwnBrowser] {
        reply(
            &planes,
            &scoped("refused", ScopeKind::Head),
            plane,
            json!({"outcome":"refused","reason":"no_grant"}),
        )
        .await;
    }
    // Desktop replies mark unless they are refusals known to carry no app text.
    for payload in [
        json!({"outcome":"screen_locked","reason":"screen_locked","remedy":"unlock"}),
        json!({"outcome":"invalid_request","field":"app","reason":"empty_value"}),
        json!({"outcome":"blocking_capacity_exhausted",
            "detail":{"dispatched":false,"step":"read","call":"read_state"},"remedy":"retry"}),
        json!({"outcome":"cancelled"}),
    ] {
        reply(
            &planes,
            &scoped("refused", ScopeKind::Head),
            ReplyPlane::DesktopApp,
            payload,
        )
        .await;
    }
    assert_eq!(
        query(&planes, "refused").await,
        json!({"private_content":false,"sources":[]})
    );
}

/// A run's output returns to its head, so a run's read marks the head too,
/// and the head's other runs inherit the mark through it. A head's own read
/// marks all its runs.
#[tokio::test]
async fn run_marks_reach_their_head_and_its_other_runs() {
    let scratch = Scratch::new();
    for scratch in [None, Some(&scratch)] {
        Box::pin(check_sibling_inheritance(scratch)).await;
    }
}

async fn check_sibling_inheritance(scratch: Option<&Scratch>) {
    let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
    if let Some(scratch) = scratch {
        planes.private_content = Arc::new(durable_store(scratch.path()));
    }
    let first = run(&planes, "run-one", 2);
    let second = run(&planes, "run-two", 3);
    let head = first.codemode_head.as_ref().unwrap().scope.as_ref();
    let first_stamp = first.scope.as_ref().unwrap();
    let second_stamp = second.scope.as_ref().unwrap();
    reply(
        &planes,
        &first,
        ReplyPlane::DesktopApp,
        json!({"state_text":"run app"}),
    )
    .await;
    assert_eq!(
        query(&planes, "head").await["sources"],
        json!(["desktop_app"])
    );
    assert_eq!(
        query_scopes(&planes, first_stamp, head).await["sources"],
        json!(["desktop_app"])
    );
    assert_eq!(
        query(&planes, "head").await["sources"],
        json!(["desktop_app"])
    );
    assert_eq!(
        query_scopes(&planes, second_stamp, head).await["sources"],
        json!(["desktop_app"])
    );
    assert_eq!(query(&planes, "unrelated").await["private_content"], false);
    reply(
        &planes,
        &scoped("head", ScopeKind::Head),
        ReplyPlane::PersonBrowser,
        json!({"state_text":"head page"}),
    )
    .await;
    assert_eq!(
        query_scopes(&planes, second_stamp, head).await["sources"],
        json!(["person_browser", "desktop_app"])
    );
    // The run keeps its own marks 24 hours; its head keeps them for life.
    let document = {
        let state = planes.private_content.state_for_test();
        (state.0, state.1)
    };
    assert!(document.0.contains(&"head".to_owned()), "{document:?}");
    assert!(document.1.contains(&"run-one".to_owned()), "{document:?}");
    assert!(!document.1.contains(&"run-two".to_owned()), "{document:?}");
    if let Some(scratch) = scratch {
        planes.private_content.wait_for_writer().await;
        let disk = scratch.document();
        assert_eq!(disk["version"], 4);
        assert_eq!(disk["runs"], json!({}));
        let refs: Vec<_> = disk["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["ref"].as_str().unwrap())
            .collect();
        assert_eq!(refs, ["head", "run-one"]);
    }
}

/// A supervisor-verified link lets a routeless run's marks reach its head,
/// and the head's other runs inherit those marks.
#[tokio::test]
async fn a_routeless_run_marks_its_verified_parent() {
    for (exact, seed) in [(false, None), (true, None), (true, Some(EMPTY_V4_MARKS))] {
        let scratch = Scratch::new();
        let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
        let head = head_stamp("named-head", FIXTURE_AGENT);
        let child = program_stamp("routeless-run", FIXTURE_AGENT, &head);
        let sibling = program_stamp("sibling-run", FIXTURE_AGENT, &head);
        let now = wall_clock_ms();
        if !exact {
            std::fs::write(scratch.path(), json!({"version":3,"heads":{},"runs":{"routeless-run":{"desktop_app":{"at_ms":now,"agent_id":FIXTURE_AGENT}}}}).to_string()).unwrap();
        } else if let Some(seed) = seed {
            std::fs::write(scratch.path(), seed).unwrap();
        }
        planes.private_content = Arc::new(durable_store(scratch.path()));
        if exact {
            planes
                .private_content
                .mark_exact_at(&child, Retention::Run, Source::DesktopApp, now)
                .await;
            let before = scratch.document();
            assert_eq!(before["version"], 4);
            let sessions = before["sessions"].as_array().unwrap();
            assert_eq!(sessions.len(), 1, "no head write before the paired query");
            assert_eq!(sessions[0]["ref"], "routeless-run");
            assert_eq!(sessions[0]["retention"], "run");
        }
        let expected = if exact {
            json!(["desktop_app"])
        } else {
            json!(ALL_SOURCES)
        };
        assert_eq!(
            query_scopes(&planes, &head, None).await["private_content"],
            false
        );
        let answer = query_scopes(&planes, &child, Some(&head)).await;
        assert_eq!(answer["sources"], expected);
        assert_eq!(
            query_scopes(&planes, &head, None).await["sources"],
            expected
        );
        let answer = query_scopes(&planes, &sibling, Some(&head)).await;
        assert_eq!(answer["sources"], expected);
        planes.private_content.wait_for_writer().await;
        let document = scratch.document();
        assert_eq!(document["version"], 4);
        assert_eq!(document["heads"], json!({}));
        let parent = &document["sessions"][0];
        assert_eq!(parent["owner"], "prefrontal");
        assert_eq!(parent["ref"], "named-head");
        assert_eq!(parent["scope_epoch"], 1);
        assert_eq!(parent["retention"], "head");
        if exact {
            assert_eq!(parent["marks"]["desktop_app"]["agent_id"], FIXTURE_AGENT);
            assert_eq!(parent["vetoes"], json!([]));
            assert_eq!(document["runs"], json!({}));
            assert_eq!(document["sessions"].as_array().unwrap().len(), 2);
        } else {
            assert_eq!(parent["marks"], json!({}));
            assert_eq!(parent["vetoes"].as_array().unwrap().len(), 1);
            assert_eq!(parent["vetoes"][0]["agent_id"], FIXTURE_AGENT);
            assert_eq!(
                document["runs"],
                json!({"routeless-run":{"desktop_app":{"at_ms":now,"agent_id":FIXTURE_AGENT}}})
            );
            let floor = cerebellum_core::format_floor::read_floors(
                &scratch.path().with_file_name("format-floor.json"),
            )
            .unwrap();
            assert_eq!(floor[private_content::PRIVATE_CONTENT_FORMAT.name], 4);
        }
        planes.private_content.shut_down_cleanly();
        let later = now + 24 * 60 * 60 * 1000 + 1;
        planes.private_content = Arc::new(PrivateContent::open_at(scratch.path(), later));
        assert_eq!(
            planes.private_content.answer_exact_at(&head, later)["sources"],
            expected
        );
        assert_eq!(
            planes.private_content.answer_exact_at(&child, later)["sources"],
            json!([]),
            "the original run has expired; its sibling can now read only the head"
        );
        assert_eq!(
            query_scopes(&planes, &sibling, Some(&head)).await["sources"],
            expected
        );
    }
}

#[tokio::test]
async fn linked_parent_marks_a_run_without_a_cerebellum_route() {
    for exact in [false, true] {
        let scratch = Scratch::new();
        let now = wall_clock_ms();
        if exact {
            scratch.seed_v4();
        } else {
            std::fs::write(
                scratch.path(),
                json!({"version":2,"heads":{},"runs":{"broca-only-run":{"desktop_app":now}}})
                    .to_string(),
            )
            .unwrap();
        }
        let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
        if exact {
            planes.private_content = Arc::new(durable_store(scratch.path()));
        }
        let head = scoped("pasting-head", ScopeKind::Head);
        let head_stamp = head.scope.as_ref().unwrap();
        let child = program_stamp("broca-only-run", FIXTURE_AGENT, head_stamp);
        reply(
            &planes,
            &head,
            ReplyPlane::PersonBrowser,
            json!({"state_text":"private text pasted into program source"}),
        )
        .await;
        let answer = query_scopes(&planes, &child, Some(head_stamp)).await;
        assert_eq!(
            answer,
            json!({"private_content":true,"sources":["person_browser"]})
        );
        if exact {
            planes
                .private_content
                .mark_exact_at(&child, Retention::Run, Source::DesktopApp, now)
                .await;
        } else {
            planes.private_content = Arc::new(durable_store(scratch.path()));
            reply(
                &planes,
                &head,
                ReplyPlane::PersonBrowser,
                json!({"state_text":"private text pasted into program source"}),
            )
            .await;
        }
        let answer = query_scopes(&planes, &child, Some(head_stamp)).await;
        assert_eq!(
            answer["sources"],
            if exact {
                json!(["person_browser", "desktop_app"])
            } else {
                json!(ALL_SOURCES)
            }
        );
        assert_eq!(
            query(&planes, "sibling-without-parent").await["private_content"],
            false
        );
        planes.private_content.wait_for_writer().await;
    }
}

#[tokio::test]
async fn an_omitted_or_substituted_linked_parent_cannot_receive_marks() {
    for (exact, seed) in [(false, None), (true, None), (true, Some(EMPTY_V4_MARKS))] {
        let scratch = Scratch::new();
        let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
        let head = head_stamp("actual-head", FIXTURE_AGENT);
        let substitute = head_stamp("substitute-head", "substitute-agent");
        let child = program_stamp("routeless-run", FIXTURE_AGENT, &head);
        let child_tuple = exact_scope(&child);
        let substitute_tuple = exact_scope(&substitute);
        let now = wall_clock_ms();
        if !exact {
            std::fs::write(scratch.path(), json!({"version":2,"heads":{"substitute-head":{"signed_in_site":now}},"runs":{"routeless-run":{"desktop_app":now}}}).to_string()).unwrap();
        } else if let Some(seed) = seed {
            std::fs::write(scratch.path(), seed).unwrap();
        }
        planes.private_content = Arc::new(durable_store(scratch.path()));
        if exact {
            planes
                .private_content
                .mark_exact_at(&child, Retention::Run, Source::DesktopApp, now)
                .await;
            planes
                .private_content
                .mark_exact_at(&substitute, Retention::Head, Source::SignedInSite, now)
                .await;
        }
        let mut supervisor = Supervisor::connect(&planes);
        let before = scratch.document();
        for parent in [None, Some(&substitute_tuple)] {
            let answer = supervisor
                .run(
                    &[(child_tuple.clone(), Some(&child))],
                    query_wire(&planes, &child_tuple, parent),
                )
                .await;
            assert_eq!(
                answer,
                json!({"private_content":true,"sources":ALL_SOURCES})
            );
            assert_eq!(
                query_scopes(&planes, &head, None).await["sources"],
                json!([])
            );
            assert_eq!(
                query_scopes(&planes, &substitute, None).await["sources"],
                if exact {
                    json!(["signed_in_site"])
                } else {
                    json!(ALL_SOURCES)
                },
            );
        }
        assert_eq!(
            query_scopes(&planes, &child, Some(&head)).await["sources"],
            if exact {
                json!(["desktop_app"])
            } else {
                json!(ALL_SOURCES)
            },
        );
        assert_eq!(
            query_scopes(&planes, &head, None).await["sources"],
            if exact {
                json!(["desktop_app"])
            } else {
                json!(ALL_SOURCES)
            }
        );
        planes.private_content.wait_for_writer().await;
        let after = scratch.document();
        if exact {
            assert_eq!(after["sessions"][1], before["sessions"][0]);
            assert_eq!(after["sessions"][1]["ref"], "substitute-head");
        } else {
            assert_eq!(
                after["heads"]["substitute-head"],
                before["heads"]["substitute-head"]
            );
        }
    }
}

#[tokio::test]
async fn query_parent_is_optional_but_strictly_validated() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    let mut supervisor = Supervisor::connect(&planes);
    let scope = exact_scope(&head_stamp("run", FIXTURE_AGENT));
    let parent = exact_scope(&head_stamp("head", FIXTURE_AGENT));
    for (params, field, reason) in [
        (
            json!({"scope":scope,"parent_scope":{"owner":parent.owner,"ref":"","scope_epoch":1}}),
            "parent_scope.ref",
            "empty_value",
        ),
        (
            json!({"scope":scope,"parent_scope":null}),
            "parent_scope",
            "wrong_type",
        ),
        (
            json!({"scope":scope,"parent_scope":42}),
            "parent_scope",
            "wrong_type",
        ),
        (
            json!({"scope":scope,"parent_scope":parent,"extra":true}),
            "extra",
            "unknown_field",
        ),
    ] {
        let (_, answer) = wire(
            &planes,
            facts("broca"),
            json!({"method":private_content::QUERY,"params":params}),
        )
        .await;
        assert_eq!(answer["outcome"], "invalid_request", "{answer}");
        assert_eq!(answer["detail"]["field"], field, "{answer}");
        assert_eq!(answer["detail"]["reason_code"], reason, "{answer}");
        supervisor.assert_idle();
    }
}

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "private-content-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(path.join("private-content")).unwrap();
        Self(path)
    }
    fn path(&self) -> PathBuf {
        self.0.join("private-content/private-content-marks.json")
    }

    fn seed_v4(&self) {
        std::fs::write(self.path(), EMPTY_V4_MARKS).unwrap();
    }

    fn document(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.path()).unwrap()).unwrap()
    }
}
/// A file-backed store whose writes may take as long as a busy build server's
/// disk needs; only the deadline test keeps the production write deadline.
fn durable_store(path: PathBuf) -> PrivateContent {
    let store = PrivateContent::open(path);
    store.set_write_deadline(std::time::Duration::from_secs(30));
    store
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn marks_survive_reload_and_raise_the_format_floor() {
    for seeded_v4 in [false, true] {
        let scratch = Scratch::new();
        if seeded_v4 {
            scratch.seed_v4();
        }
        let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
        planes.private_content = Arc::new(durable_store(scratch.path()));
        reply(
            &planes,
            &scoped("durable", ScopeKind::Head),
            ReplyPlane::PersonBrowser,
            json!({"state_text":"not stored"}),
        )
        .await;
        let bytes = std::fs::read(scratch.path()).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("not stored"));
        assert_eq!(
            query(&planes, "durable").await["sources"],
            json!(["person_browser"])
        );
        let rows = scratch.document();
        assert_eq!(rows["version"], 4);
        assert_eq!(rows["heads"], json!({}));
        let row = &rows["sessions"][0];
        assert_eq!(row["owner"], "prefrontal");
        assert_eq!(row["ref"], "durable");
        assert_eq!(row["scope_epoch"], 1);
        assert_eq!(row["retention"], "head");
        assert_eq!(row["marks"]["person_browser"]["agent_id"], FIXTURE_AGENT);
        planes.private_content.shut_down_cleanly();
        planes.private_content = Arc::new(durable_store(scratch.path()));
        assert_eq!(
            query(&planes, "durable").await["sources"],
            json!(["person_browser"])
        );
        let floor = cerebellum_core::format_floor::read_floors(
            &scratch.0.join("private-content/format-floor.json"),
        )
        .unwrap();
        assert_eq!(
            floor.get(private_content::PRIVATE_CONTENT_FORMAT.name),
            Some(&4)
        );
        assert!(
            durable_formats::readable_formats().contains(&private_content::PRIVATE_CONTENT_FORMAT)
        );
        assert!(cerebellum_core::format_floor::FLOOR_TREES.contains(&"private-content"));
        assert!(!scratch.0.join("journal/format-floor.json").exists());
        assert!(!scratch.0.join("browser/format-floor.json").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(scratch.path())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }
}

#[tokio::test]
async fn legacy_private_content_mark_answers_for_the_current_prefrontal_session() {
    for version in [3, 4] {
        let scratch = Scratch::new();
        if version == 4 {
            scratch.seed_v4();
        } else {
            std::fs::write(
                scratch.path(),
                json!({"version":3,"heads":{"rename-head":{"person_browser":{
                    "at_ms":wall_clock_ms(),"agent_id":FIXTURE_AGENT
                }}},"runs":{}})
                .to_string(),
            )
            .unwrap();
        }
        let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
        planes.private_content = Arc::new(durable_store(scratch.path()));
        let mut stamp = scoped("rename-head", ScopeKind::Head).scope.unwrap();
        // Produce an old-spelling mark without leaving an old route bound.
        stamp.owner = principal("prefrontal-core").unwrap();
        if version == 4 {
            let old = facts("prefrontal-core").with_scope(Some(stamp.clone()));
            reply(
                &planes,
                &old,
                ReplyPlane::PersonBrowser,
                json!({"state_text":"not stored"}),
            )
            .await;
        }
        let bytes = std::fs::read(scratch.path()).unwrap();
        planes.private_content.shut_down_cleanly();
        planes.private_content = Arc::new(durable_store(scratch.path()));
        assert_eq!(
            query_scopes(&planes, &stamp, None).await["sources"],
            if version == 4 {
                json!(["person_browser"])
            } else {
                json!(ALL_SOURCES)
            }
        );
        stamp.owner = principal("prefrontal").unwrap();
        let new = facts("prefrontal").with_scope(Some(stamp));
        assert!(new.agent_project_id_attested);
        let stamp = new.scope.as_ref().unwrap().clone();
        planes.routes.insert(1, 1, new);
        assert_eq!(
            query_scopes(&planes, &stamp, None).await,
            json!({"private_content":true,"sources":ALL_SOURCES})
        );
        let child = program_stamp("new-run", FIXTURE_AGENT, &stamp);
        let answer = query_scopes(&planes, &child, Some(&stamp)).await;
        assert_eq!(
            answer,
            json!({"private_content":true,"sources":ALL_SOURCES})
        );
        assert_eq!(query(&planes, "different").await["private_content"], false);
        assert_eq!(std::fs::read(scratch.path()).unwrap(), bytes);
        planes.private_content.shut_down_cleanly();
    }
}

#[tokio::test]
async fn repeat_marks_write_only_when_new_or_an_hour_old() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    async fn mark(store: &Arc<PrivateContent>, exact: bool, name: &str, source: Source, now: u64) {
        if exact {
            store
                .mark_exact_at(
                    &head_stamp(name, FIXTURE_AGENT),
                    Retention::Run,
                    source,
                    now,
                )
                .await;
        } else {
            store.mark_at(name, Retention::Run, source, now).await;
        }
    }
    for exact in [false, true] {
        let scratch = Scratch::new();
        if exact {
            scratch.seed_v4();
        }
        let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
        let store = Arc::new(durable_store(scratch.path()));
        planes.private_content = Arc::clone(&store);
        let writes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&writes);
        *store.write_hook.lock().unwrap() = Some(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        let now = wall_clock_ms();
        mark(&store, exact, "repeat", Source::PersonBrowser, now).await;
        assert_eq!(writes.load(Ordering::SeqCst), 1);
        let first = std::fs::read(scratch.path()).unwrap();
        mark(
            &store,
            exact,
            "repeat",
            Source::PersonBrowser,
            now + 3_599_999,
        )
        .await;
        assert_eq!(
            writes.load(Ordering::SeqCst),
            1,
            "an in-hour repeat must not write"
        );
        assert_eq!(std::fs::read(scratch.path()).unwrap(), first);
        assert_eq!(
            query(&planes, "repeat").await["sources"],
            if exact {
                json!(["person_browser"])
            } else {
                json!(ALL_SOURCES)
            }
        );
        mark(
            &store,
            exact,
            "repeat",
            Source::PersonBrowser,
            now + 3_600_000,
        )
        .await;
        assert_eq!(
            writes.load(Ordering::SeqCst),
            2,
            "the persisted timestamp, not the last read, sets the hour"
        );
        mark(&store, exact, "repeat", Source::DesktopApp, now + 3_600_001).await;
        assert_eq!(
            writes.load(Ordering::SeqCst),
            3,
            "a new source writes immediately"
        );
        mark(
            &store,
            exact,
            "other",
            Source::PersonBrowser,
            now + 3_600_002,
        )
        .await;
        assert_eq!(
            writes.load(Ordering::SeqCst),
            4,
            "a new scope writes immediately"
        );
        store.shut_down_cleanly_at(now + 3_600_002);
        let reloaded = Arc::new(durable_store(scratch.path()));
        let counter = Arc::clone(&writes);
        *reloaded.write_hook.lock().unwrap() = Some(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        mark(
            &reloaded,
            exact,
            "repeat",
            Source::PersonBrowser,
            now + 7_199_999,
        )
        .await;
        assert_eq!(
            writes.load(Ordering::SeqCst),
            4,
            "reload retains persisted timestamps"
        );
        mark(
            &reloaded,
            exact,
            "repeat",
            Source::PersonBrowser,
            now + 7_200_000,
        )
        .await;
        assert_eq!(
            writes.load(Ordering::SeqCst),
            5,
            "a full hour after reload is due"
        );
        if exact {
            let stamp = head_stamp("repeat", FIXTURE_AGENT);
            let mut other_owner = stamp.clone();
            other_owner.owner = principal("another-owner").unwrap();
            let mut other_epoch = stamp.clone();
            other_epoch.scope_epoch += 1;
            for (i, (stamp, retention)) in [
                (other_owner, Retention::Run),
                (other_epoch, Retention::Run),
                (stamp, Retention::Head),
            ]
            .into_iter()
            .enumerate()
            {
                reloaded
                    .mark_exact_at(&stamp, retention, Source::PersonBrowser, now + 7_200_000)
                    .await;
                assert_eq!(writes.load(Ordering::SeqCst), 6 + i);
            }
            assert_eq!(scratch.document()["version"], 4);
            assert_eq!(
                cerebellum_core::format_floor::read_floors(
                    &scratch.path().with_file_name("format-floor.json")
                )
                .unwrap()["private-content-marks"],
                4
            );
        }
        assert_eq!(reloaded.health(), "loaded");
    }
}

#[derive(Default)]
struct WriteGate {
    entered: tokio::sync::Notify,
    writes: std::sync::atomic::AtomicUsize,
    open: std::sync::Mutex<bool>,
    released: std::sync::Condvar,
}

impl WriteGate {
    fn hold(&self) {
        self.writes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.entered.notify_one();
        let guard = self.open.lock().unwrap();
        drop(self.released.wait_while(guard, |open| !*open).unwrap());
    }
}

struct ReleaseWrite(Arc<WriteGate>);
impl Drop for ReleaseWrite {
    fn drop(&mut self) {
        *self.0.open.lock().unwrap() = true;
        self.0.released.notify_all();
    }
}

/// Advances paused time to just past the private-content write deadline.
/// Tokio's timer rounds a deadline up to the next millisecond and the clock
/// down, so advancing by exactly the deadline can leave the timer unfired.
async fn past_write_deadline() {
    tokio::time::advance(std::time::Duration::from_millis(
        budgets::PRIVATE_CONTENT_WRITE.cap_ms + 1,
    ))
    .await;
}

#[tokio::test]
async fn a_stuck_write_releases_the_reply_at_its_deadline_and_fails_closed() {
    let scratch = Scratch::new();
    let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
    planes.private_content = Arc::new(PrivateContent::open(scratch.path()));
    let gate = Arc::new(WriteGate::default());
    let release = ReleaseWrite(Arc::clone(&gate));
    let held = Arc::clone(&gate);
    *planes.private_content.write_hook.lock().unwrap() = Some(Arc::new(move || held.hold()));
    let (tx, mut rx) = mpsc::channel(1);
    let facts = scoped("stuck", ScopeKind::Head);
    let send = private_content::send_reply(
        &planes,
        &facts,
        ReplyPlane::PersonBrowser,
        &tx,
        (PROTOCOL_VERSION, 2, 1, 1),
        json!({"state_text":"private content"}),
    );
    tokio::pin!(send);
    tokio::select! {
        result = &mut send => panic!("reply escaped before write gate entered: {result:?}"),
        _ = gate.entered.notified() => {}
    }
    tokio::time::pause();
    assert!(
        rx.try_recv().is_err(),
        "a needed write is awaited before delivery"
    );
    assert_eq!(
        query(&planes, "stuck").await["sources"],
        json!(["person_browser"])
    );
    past_write_deadline().await;
    tokio::select! {
        biased;
        result = &mut send => result.unwrap(),
        _ = tokio::task::yield_now() => panic!("reply still held after the private-content write deadline"),
    }
    assert_eq!(rx.recv().await.unwrap().header.ty, FrameType::Response);
    assert_eq!(planes.private_content.health(), "unreadable");
    assert_eq!(
        query(&planes, "unmarked-live").await["sources"],
        json!(["person_browser", "desktop_app", "signed_in_site"])
    );
    // The first worker still holds the sole writer permit. A second reply
    // waits only its own deadline for it, is then sent, and starts no second
    // blocking write while the disk is stuck. Paused time does not advance on
    // its own while a blocking task runs, so the test advances it explicitly.
    let started = tokio::time::Instant::now();
    let second_facts = scoped("second", ScopeKind::Head);
    let second = reply(
        &planes,
        &second_facts,
        ReplyPlane::DesktopApp,
        json!({"state_text":"second app"}),
    );
    tokio::pin!(second);
    tokio::select! {
        biased;
        _ = &mut second => panic!("the second reply skipped waiting for the writer permit"),
        _ = tokio::task::yield_now() => {}
    }
    past_write_deadline().await;
    second.await;
    assert!(
        started.elapsed()
            >= std::time::Duration::from_millis(budgets::PRIVATE_CONTENT_WRITE.cap_ms),
        "the second reply waits for the writer permit up to its deadline"
    );
    assert_eq!(
        query(&planes, "unmarked-live").await["private_content"],
        true
    );
    drop(release);
    tokio::time::resume();
    // Both reply deadlines have already been checked. The disk write can
    // finish later; wait for its permit instead of timing a filesystem sync.
    tokio::time::timeout(
        crate::test_support::HANG_GUARD,
        planes.private_content.wait_for_writer(),
    )
    .await
    .expect("the released writer must return its permit");
    assert_eq!(
        gate.writes.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the second reply must not start another write"
    );
    assert_eq!(
        planes.private_content.health(),
        "unreadable",
        "a late write cannot restore trust"
    );
    *planes.private_content.write_hook.lock().unwrap() = None;
    // The repair below must succeed even on a slow build-server disk.
    planes
        .private_content
        .set_write_deadline(std::time::Duration::from_secs(30));
    planes
        .private_content
        .mark("stuck", Retention::Head, Source::PersonBrowser)
        .await;
    assert_eq!(
        query(&planes, "unmarked-live").await["private_content"],
        false
    );
    let document: Value = serde_json::from_slice(&std::fs::read(scratch.path()).unwrap()).unwrap();
    assert!(document["heads"].get("second").is_none());
    let second = &document["sessions"][0];
    // The repair wrote the exact mark whose own write timed out.
    assert_eq!(second["owner"], "prefrontal");
    assert_eq!(second["ref"], "second");
    assert_eq!(second["scope_epoch"], 1);
    assert_eq!(second["retention"], "head");
    assert_eq!(second["marks"]["desktop_app"]["agent_id"], FIXTURE_AGENT);
    // A write failed in this process, so even a clean shutdown leaves the
    // in-use marker and the next start answers everything marked.
    planes.private_content.shut_down_cleanly();
    let mut reloaded = isolated_test_planes(&Arc::new(HealthState::new()));
    reloaded.private_content = Arc::new(durable_store(scratch.path()));
    assert_eq!(
        query(&reloaded, "unmarked-live").await["private_content"],
        true
    );
}

const ALL_SOURCES: [&str; 3] = ["person_browser", "desktop_app", "signed_in_site"];

/// A store that could not be read at startup hides marks it cannot see, and
/// head marks never expire. It is never written over and answers everything
/// marked until it loads, across restarts and however long that takes.
#[tokio::test]
async fn a_corrupt_store_is_never_written_over_and_stays_marked() {
    let scratch = Scratch::new();
    let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
    planes.private_content = Arc::new(durable_store(scratch.path()));
    reply(
        &planes,
        &scoped("earlier", ScopeKind::Head),
        ReplyPlane::PersonBrowser,
        json!({"state_text":"private page"}),
    )
    .await;
    planes.private_content.shut_down_cleanly();
    std::fs::write(scratch.path(), b"not json").unwrap();
    planes.private_content = Arc::new(durable_store(scratch.path()));
    assert_eq!(
        query(&planes, "unmarked-live").await,
        json!({"private_content":true,"sources":ALL_SOURCES})
    );
    assert_eq!(planes.private_content.health(), "unreadable");
    let (tx, mut rx) = mpsc::channel(1);
    handle_control_request(
        request(0, json!({"op":"health.check"})),
        &tx,
        &planes.health,
        &planes.routes,
        Some(&planes),
    )
    .await
    .unwrap();
    let health: Value = serde_json::from_slice(&rx.recv().await.unwrap().body).unwrap();
    assert_eq!(health["metrics"]["privateContentStore"], "unreadable");
    reply(
        &planes,
        &scoped("later", ScopeKind::Head),
        ReplyPlane::DesktopApp,
        json!({"state_text":"app"}),
    )
    .await;
    assert_eq!(
        std::fs::read(scratch.path()).unwrap(),
        b"not json",
        "a write must not replace a file whose marks were never read"
    );
    assert_eq!(
        query(&planes, "earlier").await["sources"],
        json!(ALL_SOURCES)
    );
    assert_eq!(planes.private_content.health(), "unreadable");
    planes.private_content.shut_down_cleanly();
    planes.private_content = Arc::new(durable_store(scratch.path()));
    assert_eq!(
        query(&planes, "earlier").await["sources"],
        json!(ALL_SOURCES)
    );
    // Head marks never expire, so no amount of time makes replacing the
    // file safe: a month later it is still untouched and still marked.
    let month_later = wall_clock_ms() + 30 * 24 * 60 * 60 * 1000;
    planes
        .private_content
        .mark_at("fresh", Retention::Head, Source::DesktopApp, month_later)
        .await;
    assert_eq!(std::fs::read(scratch.path()).unwrap(), b"not json");
    assert_eq!(
        planes.private_content.answer(&["unknown"], month_later)["sources"],
        json!(ALL_SOURCES)
    );
    assert_eq!(planes.private_content.health(), "unreadable");
}

/// A store unreadable at startup that reads on a later attempt keeps every
/// mark it held: the retry merges before writing.
#[tokio::test]
async fn a_store_readable_on_retry_keeps_its_marks() {
    for (recovered_version, seed) in [(3, None), (4, None), (4, Some(EMPTY_V4_MARKS))] {
        let scratch = Scratch::new();
        if recovered_version == 3 {
            std::fs::write(
                scratch.path(),
                json!({"version":3,"heads":{"earlier":{"person_browser":{
                    "at_ms":wall_clock_ms(),"agent_id":FIXTURE_AGENT
                }}},"runs":{}})
                .to_string(),
            )
            .unwrap();
        } else if let Some(seed) = seed {
            std::fs::write(scratch.path(), seed).unwrap();
        }
        let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
        planes.private_content = Arc::new(durable_store(scratch.path()));
        if recovered_version == 4 {
            reply(
                &planes,
                &scoped("earlier", ScopeKind::Head),
                ReplyPlane::PersonBrowser,
                json!({"state_text":"private page"}),
            )
            .await;
        }
        planes.private_content.shut_down_cleanly();
        let good = std::fs::read(scratch.path()).unwrap();
        let recovered: Value = serde_json::from_slice(&good).unwrap();
        std::fs::write(scratch.path(), b"not json").unwrap();
        planes.private_content = Arc::new(durable_store(scratch.path()));
        assert_eq!(planes.private_content.health(), "unreadable");
        reply(
            &planes,
            &scoped("later", ScopeKind::Head),
            ReplyPlane::DesktopApp,
            json!({"state_text":"app"}),
        )
        .await;
        assert_eq!(std::fs::read(scratch.path()).unwrap(), b"not json");
        assert_eq!(planes.private_content.health(), "unreadable");
        std::fs::write(scratch.path(), &good).unwrap();
        // An unrelated write triggers recovery without delivering the pending
        // mark again. The merge must keep both it and the recovered rows.
        assert!(
            planes
                .private_content
                .import_agent("repair-agent", &[Source::SignedInSite].into())
                .await
        );
        assert_eq!(planes.private_content.health(), "loaded");
        assert_eq!(
            query(&planes, "unmarked-live").await["private_content"],
            false
        );
        let earlier_sources = if recovered_version == 4 {
            json!(["person_browser"])
        } else {
            json!(ALL_SOURCES)
        };
        assert_eq!(query(&planes, "earlier").await["sources"], earlier_sources);
        assert_eq!(
            query(&planes, "later").await["sources"],
            json!(["desktop_app"])
        );
        let document = scratch.document();
        assert_eq!(document["version"], 4);
        assert_eq!(document["heads"], recovered["heads"]);
        if recovered_version == 4 {
            assert_eq!(document["sessions"][0], recovered["sessions"][0]);
            assert_eq!(document["sessions"][0]["ref"], "earlier");
        }
        let later = document["sessions"].as_array().unwrap().last().unwrap();
        assert_eq!(later["owner"], "prefrontal");
        assert_eq!(later["ref"], "later");
        assert_eq!(later["scope_epoch"], 1);
        assert_eq!(later["retention"], "head");
        assert_eq!(later["marks"]["desktop_app"]["agent_id"], FIXTURE_AGENT);
        let mut next_epoch = head_stamp("later", FIXTURE_AGENT);
        next_epoch.scope_epoch += 1;
        assert_eq!(
            query_scopes(&planes, &next_epoch, None).await["private_content"],
            false
        );
        planes.private_content.shut_down_cleanly();
        let start = wall_clock_ms();
        planes.private_content = Arc::new(PrivateContent::open_at(scratch.path(), start));
        // The earlier failed write keeps the running marker even after repair.
        assert_eq!(query(&planes, "later").await["sources"], json!(ALL_SOURCES));
        let reopened = &planes.private_content;
        let after = start + DAY;
        let later_sources = json!(["desktop_app"]);
        assert_eq!(
            reopened.answer_exact_at(&head_stamp("later", FIXTURE_AGENT), after)["sources"],
            later_sources
        );
        assert_eq!(
            reopened.answer_exact_at(&head_stamp("earlier", FIXTURE_AGENT), after)["sources"],
            earlier_sources
        );
        assert_eq!(
            reopened.answer_exact_at(&next_epoch, after)["sources"],
            json!([])
        );
        assert_eq!(
            reopened.answer_exact_at(&head_stamp("unmarked-live", FIXTURE_AGENT), after)["sources"],
            json!([])
        );
        reopened.shut_down_cleanly_at(after);
        planes.private_content = Arc::new(PrivateContent::open_at(scratch.path(), after));
        assert_eq!(query(&planes, "later").await["sources"], later_sources);
    }
}

/// Head marks never expire: a head keeps what it read in its context for its
/// whole life. Run marks lapse 24 hours after their latest read.
#[tokio::test]
async fn run_marks_expire_after_a_day_but_head_marks_never_do() {
    let scratch = Scratch::new();
    let now = wall_clock_ms();
    let day = 24 * 60 * 60 * 1000;
    std::fs::write(
        scratch.path(),
        serde_json::to_vec(&json!({"version":2,
            "heads":{"old-head":{"person_browser":now - 30 * day}},
            "runs":{
                "expired":{"person_browser":now - day},
                "recent":{"desktop_app":now}
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
    planes.private_content = Arc::new(durable_store(scratch.path()));
    assert_eq!(query(&planes, "expired").await["private_content"], false);
    assert_eq!(
        query(&planes, "recent").await["sources"],
        json!(ALL_SOURCES)
    );
    assert_eq!(
        query(&planes, "old-head").await["sources"],
        json!(ALL_SOURCES)
    );
    planes
        .private_content
        .mark("new", Retention::Run, Source::SignedInSite)
        .await;
    let document: Value = serde_json::from_slice(&std::fs::read(scratch.path()).unwrap()).unwrap();
    assert!(document["runs"].get("expired").is_none(), "{document}");
    assert!(document["heads"].get("old-head").is_some(), "{document}");

    let exact = Scratch::new();
    exact.seed_v4();
    planes.private_content = Arc::new(durable_store(exact.path()));
    for (name, retention, source, at) in [
        (
            "old-head",
            Retention::Head,
            Source::PersonBrowser,
            now - 30 * day,
        ),
        ("expired", Retention::Run, Source::PersonBrowser, now - day),
        ("recent", Retention::Run, Source::DesktopApp, now),
    ] {
        planes
            .private_content
            .mark_exact_at(&head_stamp(name, FIXTURE_AGENT), retention, source, at)
            .await;
    }
    assert_eq!(query(&planes, "expired").await["private_content"], false);
    assert_eq!(
        query(&planes, "recent").await["sources"],
        json!(["desktop_app"])
    );
    assert_eq!(
        query(&planes, "old-head").await["sources"],
        json!(["person_browser"])
    );
}

/// The first stored shape is read as it is and rewritten as version 2, with
/// the floor raised, only by the first write: until then a build that reads
/// only version 1 can still be swapped back in.
#[tokio::test]
async fn a_version_one_store_is_read_and_rewritten_only_by_a_write() {
    let scratch = Scratch::new();
    let now = wall_clock_ms();
    let original =
        serde_json::to_vec(&json!({"version":1,"scopes":{"v1-scope":{"desktop_app":now - 1000}}}))
            .unwrap();
    std::fs::write(scratch.path(), &original).unwrap();
    let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
    planes.private_content = Arc::new(durable_store(scratch.path()));
    assert_eq!(
        query(&planes, "v1-scope").await["sources"],
        json!(ALL_SOURCES)
    );
    assert_eq!(std::fs::read(scratch.path()).unwrap(), original);
    let floor_file = scratch.0.join("private-content/format-floor.json");
    assert!(!floor_file.exists(), "opening must not raise the floor");
    planes
        .private_content
        .mark("v2-scope", Retention::Run, Source::PersonBrowser)
        .await;
    let document: Value = serde_json::from_slice(&std::fs::read(scratch.path()).unwrap()).unwrap();
    assert_eq!(document["version"], 2);
    assert!(
        document["heads"]["v1-scope"].get("desktop_app").is_some(),
        "{document}"
    );
    assert!(
        document["runs"]["v2-scope"].get("person_browser").is_some(),
        "{document}"
    );
    let floor = cerebellum_core::format_floor::read_floors(&floor_file).unwrap();
    assert_eq!(
        floor.get(private_content::PRIVATE_CONTENT_FORMAT.name),
        Some(&2)
    );
    let exact = Scratch::new();
    exact.seed_v4();
    planes.private_content = Arc::new(durable_store(exact.path()));
    planes
        .private_content
        .mark_exact_at(
            &head_stamp("v1-scope", FIXTURE_AGENT),
            Retention::Head,
            Source::DesktopApp,
            now - 1000,
        )
        .await;
    assert_eq!(
        query(&planes, "v1-scope").await["sources"],
        json!(["desktop_app"])
    );
}

#[tokio::test]
async fn only_broca_can_query_and_broca_has_no_other_authority() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    let mut supervisor = Supervisor::connect(&planes);
    let scope = exact_scope(&head_stamp("live", FIXTURE_AGENT));
    for module in [
        "prefrontal",
        "prefrontal-core",
        "cingulate",
        "basal",
        "other",
    ] {
        let (ty, body) = wire(
            &planes,
            facts(module),
            json!({"method":private_content::QUERY,"params":{"scope":scope}}),
        )
        .await;
        assert_eq!(ty, FrameType::Error, "{module}");
        assert_eq!(body["code"], "principal_denied", "{module}: {body}");
        supervisor.assert_idle();
    }
    let (ty, body) = wire(
        &planes,
        facts("broca"),
        json!({"method":"permissions.list","params":{}}),
    )
    .await;
    assert_eq!(ty, FrameType::Error);
    assert_eq!(body["code"], "principal_denied");
    supervisor.assert_idle();
    assert_eq!(query(&planes, "live").await["private_content"], false);
}

#[tokio::test]
async fn broca_bind_is_management_only_and_queries_do_not_wait_for_browser_work() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    for (target, admitted) in [
        (
            RouteTarget::ManagementSurface {
                module_id: "cerebellum".into(),
            },
            true,
        ),
        (
            RouteTarget::ToolProvider {
                module_id: "cerebellum".into(),
            },
            false,
        ),
    ] {
        let bind = ModuleControlRequest::RouteBind {
            route_channel: 8,
            epoch: 1,
            principal: principal("broca"),
            identity: subc_protocol::BindIdentity::new("test", "session"),
            admission_facts: None,
            consumer_capabilities: None,
            target,
            scope: None,
            role_versions: None,
            call_mode: None,
        };
        let (tx, mut rx) = mpsc::channel(8);
        handle_control_request(
            request(0, serde_json::to_value(bind).unwrap()),
            &tx,
            &planes.health,
            &planes.routes,
            Some(&planes),
        )
        .await
        .unwrap();
        let response = rx.recv().await.unwrap();
        assert_eq!(response.header.ty == FrameType::Response, admitted);
    }
    let (_guard, _) = planes
        .browser_queue
        .arrive("conversation".into(), None)
        .acquire()
        .await;
    let answer = tokio::time::timeout(std::time::Duration::from_secs(2), query(&planes, "live"))
        .await
        .unwrap();
    assert_eq!(answer["private_content"], false);
}

#[tokio::test]
async fn images_nested_reads_and_intercepted_page_names_are_content() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    planes
        .signed_in
        .record("fixture-agent", "default", "https://example.com")
        .unwrap();
    for (scope, plane, payload, source) in [
        (
            "image",
            ReplyPlane::DesktopApp,
            json!({"image":{"data_b64":"pixels"}}),
            "desktop_app",
        ),
        (
            "nested",
            ReplyPlane::PersonBrowser,
            json!({"read_page":{"state_text":"page"}}),
            "person_browser",
        ),
        (
            "hit",
            ReplyPlane::OwnBrowser,
            json!({"outcome":"click_intercepted","detail":{"hit_name":"private name"}}),
            "signed_in_site",
        ),
    ] {
        reply(&planes, &scoped(scope, ScopeKind::Head), plane, payload).await;
        assert_eq!(query(&planes, scope).await["sources"], json!([source]));
    }
}

#[tokio::test]
async fn a_linked_flow_neither_borrows_a_screenshot_nor_marks_its_parent() {
    // Keep the owner and Fonso identical in the second case. The flow itself
    // must prevent inheritance, not just the owner mismatch in the first case.
    for owner in ["basal", "prefrontal"] {
        check_linked_flow(owner).await;
    }
}

async fn check_linked_flow(owner: &str) {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    let head = head_stamp("flow-parent", FIXTURE_AGENT);
    let flow = ScopeStamp::new(principal(owner).unwrap(), "flow", 0, ScopeKind::Ephemeral)
        .with_owner_authorized(true)
        .with_attributes(
            ScopeAttributes::new()
                .with_agent_id(Some(FIXTURE_AGENT.into()))
                .with_flow_id(Some("flow-id".into())),
        )
        .with_parent(Some(exact_scope(&head)))
        .with_parent_state(Some(ParentState::Linked));
    let delivery = bind_tool_scope(&flow);
    planes.routes.insert(2, 1, bind_tool_scope(&head));
    let mut image = json!({"image":{"data_b64":"cGl4ZWxz", "mime":"image/png"}});
    crate::image_handles::mint_reply(&planes, &delivery, ReplyPlane::DesktopApp, &mut image);
    let handle = image["image_handle"].as_str().expect("flow capture");
    reply(&planes, &delivery, ReplyPlane::DesktopApp, image.clone()).await;
    assert_eq!(
        query_scopes(&planes, &head, None).await["private_content"],
        false
    );
    assert_eq!(
        query_scopes(&planes, &flow, None).await["sources"],
        json!(["desktop_app"])
    );
    let mut supervisor = Supervisor::connect(&planes);
    assert_pixels(&resolve_image(&planes, &mut supervisor, &flow, None, handle).await);
    let mut head_image = image.clone();
    head_image.as_object_mut().unwrap().remove("image_handle");
    crate::image_handles::mint_reply(
        &planes,
        &bind_tool_scope(&head),
        ReplyPlane::DesktopApp,
        &mut head_image,
    );
    let head_handle = head_image["image_handle"].as_str().unwrap();
    let requested = exact_scope(&flow);
    let mut params = scope_params(&requested, Some(&exact_scope(&head)));
    params["handle"] = json!(head_handle);
    let refused = supervisor
        .run(
            &[(requested, Some(&flow))],
            wire_frame(
                &planes,
                facts("broca"),
                json!({"method":"image.resolve","params":params}),
            ),
        )
        .await;
    assert_eq!(
        serde_json::from_slice::<Value>(&refused.body).unwrap()["outcome"],
        "image_unavailable"
    );
}

#[tokio::test]
async fn flow_content_stays_in_the_flow_scope() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    let flow = facts("basal").with_scope(Some(
        ScopeStamp::new(
            principal("prefrontal").unwrap(),
            "flow",
            1,
            ScopeKind::Ephemeral,
        )
        .with_owner_authorized(true)
        .with_attributes(
            ScopeAttributes::new()
                .with_agent_id(Some("fixture-agent".into()))
                .with_flow_id(Some("flow-id".into()))
                .with_delegates(true),
        ),
    ));
    reply(
        &planes,
        &flow,
        ReplyPlane::PersonBrowser,
        json!({"state_text":"flow page"}),
    )
    .await;
    assert_eq!(
        query_scopes(&planes, flow.scope.as_ref().unwrap(), None).await["sources"],
        json!(["person_browser"])
    );
    let mut other = flow.scope.unwrap();
    other.scope_ref = "other-flow".into();
    other.attributes.flow_id = Some("other-flow-id".into());
    assert_eq!(
        query_scopes(&planes, &other, None).await["private_content"],
        false
    );
}

#[tokio::test]
async fn a_failed_floor_write_fails_closed_without_writing_marks() {
    let scratch = Scratch::new();
    std::fs::create_dir_all(scratch.0.join("private-content/format-floor.json")).unwrap();
    let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
    planes.private_content = Arc::new(durable_store(scratch.path()));
    reply(
        &planes,
        &scoped("write-failure", ScopeKind::Head),
        ReplyPlane::PersonBrowser,
        json!({"state_text":"page"}),
    )
    .await;
    assert!(!scratch.path().exists());
    assert_eq!(planes.private_content.health(), "unreadable");
    assert_eq!(
        query(&planes, "unmarked-live").await["sources"],
        json!(["person_browser", "desktop_app", "signed_in_site"])
    );
}

fn capture_site() -> (Arc<agent_grants::AgentGrants>, agent_grants::GrantUse) {
    use agent_grants::{
        AgentGrant, AgentGrants, BrowserTarget, GrantDemand, GrantHolder, GrantSubject,
    };
    let store = Arc::new(AgentGrants::in_memory(Some("machine".into())));
    let holder = GrantHolder::Head {
        agent_id: FIXTURE_AGENT.into(),
    };
    let target = BrowserTarget::UserBrowser;
    let origin = "https://example.com";
    let now = store.now_ms();
    store
        .seed_grant(
            AgentGrant {
                id: String::new(),
                holder: holder.clone(),
                subject: GrantSubject::Origin(origin.into()),
                browser_target: Some(target),
                machine_uuid: "machine".into(),
                granted_at_ms: now,
                expires_at_ms: None,
                card_ref: Some("fixture".into()),
                max_level: 1,
                hazards: vec![],
                team_id: None,
                designated_requirement: None,
            },
            now,
        )
        .unwrap();
    let used = store
        .authorize(
            &holder,
            GrantDemand::Browser {
                target,
                origin: origin.into(),
                severity: authorization::Severity::new(1, false, false),
                hazards: Default::default(),
            },
        )
        .unwrap();
    (store, used)
}

fn capture_planes() -> (Planes, agent_grants::GrantUse) {
    let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
    let (store, used) = capture_site();
    planes.management = Arc::new(
        management::ManagementPlane::new(Arc::new(
            crate::computer_capability::apps::PlatformResolver::new(),
        ))
        .with_agent_grants(store),
    );
    (planes, used)
}

#[test]
fn a_live_page_proof_cannot_authorize_delivery_from_a_different_store() {
    let (planes, _) = capture_planes();
    let (other, used) = capture_site();
    let proof = grant_enforcement::reply_release::COLLECTOR.sync_scope(Default::default(), || {
        grant_enforcement::track(&used);
        grant_enforcement::reply_release::mark_page().unwrap()
    });
    let permits = |store: &agent_grants::AgentGrants| {
        grant_enforcement::reply_release::PageProof::with_live_check(store, |live| live(&proof))
    };
    assert!(permits(&other));
    assert!(!permits(planes.management.agent_grants()));
}

#[tokio::test]
async fn delivered_codemode_image_handle_marks_before_resolve() {
    for (plane, source) in [
        (ReplyPlane::PersonBrowser, "person_browser"),
        (ReplyPlane::DesktopApp, "desktop_app"),
        (ReplyPlane::OwnBrowser, "signed_in_site"),
    ] {
        let (planes, used) = capture_planes();
        let capture_facts = run(&planes, "withheld", 2);
        let capture = capture_facts.scope.as_ref().unwrap();
        let head = capture_facts
            .codemode_head
            .as_ref()
            .unwrap()
            .scope
            .as_ref()
            .unwrap();
        planes
            .signed_in
            .record("fixture", "default", "https://example.com")
            .unwrap();
        let mut image = json!({"image":{"data_b64":"cGl4ZWxz", "mime":"image/png"}});
        let store = planes.management.agent_grants();
        grant_enforcement::reply_release::COLLECTOR.sync_scope(Default::default(), || {
            if matches!(plane, ReplyPlane::PersonBrowser) {
                grant_enforcement::track(&used);
                grant_enforcement::reply_release::mark_page().unwrap();
            }
            crate::image_handles::mint_reply(&planes, &capture_facts, plane, &mut image);
        });
        let handle = image["image_handle"]
            .as_str()
            .expect("minted handle")
            .to_owned();
        let (tx, mut rx) = mpsc::channel(1);
        codemode::CALL_DETAIL
            .scope(
                std::cell::RefCell::new(Some(json!({"action":"screenshot"}))),
                async {
                    private_content::send_reply(
                        &planes,
                        &capture_facts,
                        plane,
                        &tx,
                        (PROTOCOL_VERSION, 2, 1, 1),
                        image,
                    )
                    .await
                    .unwrap();
                },
            )
            .await;
        let delivered: Value = serde_json::from_slice(&rx.recv().await.unwrap().body).unwrap();
        assert!(delivered["image"].get("data_b64").is_none());
        assert_eq!(delivered["image_handle"], handle);
        assert_eq!(
            query_scopes(&planes, capture, Some(head)).await["sources"],
            json!([source])
        );
        assert_eq!(query(&planes, "head").await["sources"], json!([source]));

        let mut supervisor = Supervisor::connect(&planes);
        let resolved = resolve_image(&planes, &mut supervisor, capture, Some(head), &handle).await;
        assert_pixels(&resolved);
        assert!(store.revoke(&used.row().id, store.now_ms()).unwrap());
        let after = resolve_image(&planes, &mut supervisor, capture, Some(head), &handle).await;
        if matches!(plane, ReplyPlane::PersonBrowser) {
            let body: Value = serde_json::from_slice(&after.body).unwrap();
            assert_eq!(body["outcome"], "image_unavailable");
        } else {
            assert_pixels(&after);
        }
        assert_eq!(
            query_scopes(&planes, capture, Some(head)).await["sources"],
            json!([source])
        );
    }
}

async fn resolve_image(
    planes: &Planes,
    supervisor: &mut Supervisor<'_>,
    scope: &ScopeStamp,
    parent: Option<&ScopeStamp>,
    handle: &str,
) -> Frame {
    let scope_tuple = exact_scope(scope);
    let parent_tuple = parent.map(exact_scope);
    let mut params = scope_params(&scope_tuple, parent_tuple.as_ref());
    params["handle"] = json!(handle);
    supervisor
        .live(
            scope,
            parent,
            wire_frame(
                planes,
                facts("broca"),
                json!({"method":"image.resolve","params":params}),
            ),
        )
        .await
}

#[tokio::test(start_paused = true)]
async fn private_content_query_after_restart_does_not_authorize_an_image() {
    use tokio::time::Instant;

    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    let scope = head_stamp("restart-head", FIXTURE_AGENT);
    let tuple = exact_scope(&scope);
    let capture_facts = bind_tool_scope(&scope);
    let mut image = json!({"image":{"data_b64":"cGl4ZWxz", "mime":"image/png"}});
    crate::image_handles::mint_reply(&planes, &capture_facts, ReplyPlane::OwnBrowser, &mut image);
    let handle = image["image_handle"].as_str().expect("minted handle");
    let mut supervisor = Supervisor::connect(&planes);

    let verified = supervisor
        .live(&scope, None, query_wire(&planes, &tuple, None))
        .await;
    assert_eq!(verified, json!({"private_content":false,"sources":[]}));
    assert_pixels(&resolve_image(&planes, &mut supervisor, &scope, None, handle).await);

    let mut query_after_restart = None;
    for (method, params) in [
        ("image.resolve", json!({"scope":tuple,"handle":handle})),
        ("private_content.query", json!({"scope":tuple})),
    ] {
        let start = Instant::now();
        let budget = Duration::from_millis(900);
        let call = crate::call_context::CALL_DEADLINE.scope(
            start + budget,
            wire_frame(
                &planes,
                facts("broca"),
                json!({"method":method,"params":params}),
            ),
        );
        tokio::pin!(call);
        let mut probes = 0;
        let response = loop {
            tokio::select! {
                response = &mut call => break response,
                corr = supervisor.describe(&tuple) => {
                    probes += 1;
                    assert!(planes.scopes.control.deliver(corr, scope_watch::ControlAnswer::Response(json!({
                        "op":"scope.describe", "status":"not_live", "daemon_incarnation":"restarted",
                        "owner_synced":false, "owner_configured":true,
                    }))));
                }
            }
        };
        assert!(probes > 1, "{method} did not retry after restart");
        assert_eq!(
            start.elapsed(),
            budget,
            "{method} did not wait out its deadline"
        );
        supervisor.assert_idle();
        assert_eq!(response.header.ty, FrameType::Response);
        assert!(
            !response.header.flags.is_binary(),
            "{method} released an image"
        );
        let answer: Value = serde_json::from_slice(&response.body).unwrap();
        if method == "image.resolve" {
            assert_eq!(
                answer,
                json!({"outcome":"image_unavailable","context":null,"session":null,
                "detail":{"field":"handle"}})
            );
        } else {
            query_after_restart = Some(answer);
        }
    }

    let absent = supervisor
        .run(&[(tuple.clone(), None)], query_wire(&planes, &tuple, None))
        .await;
    assert_eq!(
        absent,
        json!({"private_content":true,"sources":ALL_SOURCES})
    );
    assert_eq!(
        query_after_restart.unwrap(),
        json!({"outcome":"session_unverified",
        "context":null,"session":null,"detail":{"retry":true}})
    );
}

const LINKED_QUERY_BUDGET: Duration = Duration::from_millis(500);

async fn query_linked_child_with_unsynced_head(
    planes: &Planes,
    child: &ScopeStamp,
    head: &ScopeStamp,
    on_head_retry: impl FnOnce(),
) -> (Value, usize) {
    let child_tuple = exact_scope(child);
    let head_tuple = exact_scope(head);
    let mut supervisor = Supervisor::connect(planes);
    let start = tokio::time::Instant::now();
    let query = scope_watch::BROKER_TEST_WALL_ORIGIN.scope(
        start,
        crate::call_context::CALL_DEADLINE.scope(
            start + LINKED_QUERY_BUDGET,
            query_wire(planes, &child_tuple, Some(&head_tuple)),
        ),
    );
    tokio::pin!(query);
    let mut child_described = false;
    let mut head_probes = 0;
    let mut on_head_retry = Some(on_head_retry);
    let answer = loop {
        let target = if child_described {
            &head_tuple
        } else {
            &child_tuple
        };
        tokio::select! {
            answer = &mut query => break answer,
            corr = supervisor.describe(target) => {
                let reply = if child_described {
                    head_probes += 1;
                    if head_probes == 2 {
                        on_head_retry.take().unwrap()();
                    }
                    json!({"op":"scope.describe", "status":"not_live", "daemon_incarnation":"restarted",
                        "owner_synced":false, "owner_configured":true})
                } else {
                    child_described = true;
                    json!({"op":"scope.describe", "status":"live", "daemon_incarnation":"restarted",
                        "owner_synced":true, "owner_configured":true,
                        "scope_epoch":child.scope_epoch, "scope":child})
                };
                assert!(planes.scopes.control.deliver(corr, scope_watch::ControlAnswer::Response(reply)));
            }
        }
    };
    assert!(child_described);
    supervisor.assert_idle();
    (answer, head_probes)
}

#[tokio::test(start_paused = true)]
async fn private_content_query_linked_child_without_agent_does_not_probe_head() {
    for agent_id in [None, Some(String::new())] {
        let planes = isolated_test_planes(&Arc::new(HealthState::new()));
        let head = head_stamp("head", FIXTURE_AGENT);
        let mut child = program_stamp("child", FIXTURE_AGENT, &head);
        child.attributes.agent_id = agent_id;

        let (answer, head_probes) =
            query_linked_child_with_unsynced_head(&planes, &child, &head, || {}).await;
        assert_eq!(
            answer,
            json!({"private_content":true,"sources":ALL_SOURCES})
        );
        assert_eq!(head_probes, 0);
    }
}

#[tokio::test(start_paused = true)]
async fn private_content_query_linked_child_expires_during_head_resync() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    let head = head_stamp("head", FIXTURE_AGENT);
    let mut child = program_stamp("child", FIXTURE_AGENT, &head);
    child.expires_at_ms = Some(475);

    let start = tokio::time::Instant::now();
    let (answer, head_probes) =
        query_linked_child_with_unsynced_head(&planes, &child, &head, || {}).await;
    assert!(
        head_probes > 1,
        "the child was live when the head lookup started"
    );
    assert_eq!(start.elapsed(), LINKED_QUERY_BUDGET);
    assert_eq!(
        answer,
        json!({"private_content":true,"sources":ALL_SOURCES})
    );
}

#[tokio::test(start_paused = true)]
async fn private_content_query_linked_child_still_live_at_head_resync_deadline() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    let head = head_stamp("head", FIXTURE_AGENT);
    let mut child = program_stamp("child", FIXTURE_AGENT, &head);
    child.expires_at_ms = Some(501);

    let start = tokio::time::Instant::now();
    let (answer, head_probes) =
        query_linked_child_with_unsynced_head(&planes, &child, &head, || {}).await;
    assert!(head_probes > 1);
    assert_eq!(start.elapsed(), LINKED_QUERY_BUDGET);
    assert_eq!(
        answer,
        json!({"outcome":"session_unverified","context":null,"session":null,"detail":{"retry":true}})
    );
}

#[tokio::test(start_paused = true)]
async fn private_content_query_linked_child_or_head_epoch_advances_during_resync() {
    let head = head_stamp("head", FIXTURE_AGENT);
    let child = program_stamp("child", FIXTURE_AGENT, &head);
    for stamp in [&child, &head] {
        let planes = isolated_test_planes(&Arc::new(HealthState::new()));
        let mut newer = stamp.clone();
        newer.scope_epoch += 1;

        let (answer, head_probes) =
            query_linked_child_with_unsynced_head(&planes, &child, &head, || {
                planes.scopes.note_capture_epoch(&newer);
            })
            .await;
        assert!(head_probes > 1, "the epoch advanced during a head retry");
        assert_eq!(
            answer,
            json!({"private_content":true,"sources":ALL_SOURCES}),
            "{}",
            stamp.scope_ref
        );
    }
}

fn assert_pixels(resolved: &Frame) {
    assert_eq!(resolved.header.ty, FrameType::Response);
    assert!(resolved.header.flags.is_binary());
    let head_len = u32::from_be_bytes(resolved.body[..4].try_into().unwrap()) as usize;
    let head: Value = serde_json::from_slice(&resolved.body[4..4 + head_len]).unwrap();
    assert_eq!(head["content_type"], "image/png");
    assert_eq!(head["length"], 6);
    assert_eq!(&resolved.body[4 + head_len..], b"pixels");
}

#[tokio::test]
async fn self_only_images_preserve_the_presence_and_identity_of_the_fonso() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    let mut supervisor = Supervisor::connect(&planes);
    let mut global = head_stamp("global", FIXTURE_AGENT);
    global.attributes.agent_id = None;
    let named = head_stamp("global", FIXTURE_AGENT);
    let other = head_stamp("global", "another-agent");
    for (owner, different) in [(&global, &named), (&named, &global), (&named, &other)] {
        let mut image = json!({"image":{"data_b64":"cGl4ZWxz", "mime":"image/png"}});
        crate::image_handles::mint_reply(
            &planes,
            &bind_tool_scope(owner),
            ReplyPlane::OwnBrowser,
            &mut image,
        );
        let handle = image["image_handle"].as_str().unwrap();
        let refused = resolve_image(&planes, &mut supervisor, different, None, handle).await;
        assert_eq!(
            serde_json::from_slice::<Value>(&refused.body).unwrap()["outcome"],
            "image_unavailable"
        );
        assert_pixels(&resolve_image(&planes, &mut supervisor, owner, None, handle).await);
    }
}

#[tokio::test]
async fn a_linked_program_cannot_resolve_a_different_agents_image() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    let capture = scoped("capture-head", ScopeKind::Head);
    let head = capture.scope.as_ref().unwrap();
    let same_agent = program_stamp("local-program", FIXTURE_AGENT, head);
    let foreign = program_stamp("foreign-program", "other-agent", head);
    let mut image = json!({"image":{"data_b64":"cGl4ZWxz", "mime":"image/png"}});
    crate::image_handles::mint_reply(&planes, &capture, ReplyPlane::OwnBrowser, &mut image);
    let handle = image["image_handle"].as_str().expect("minted handle");
    let mut supervisor = Supervisor::connect(&planes);
    assert_pixels(&resolve_image(&planes, &mut supervisor, head, None, handle).await);

    let refused = resolve_image(&planes, &mut supervisor, &foreign, Some(head), handle).await;
    assert_eq!(refused.header.ty, FrameType::Response);
    assert!(!refused.header.flags.is_binary());
    assert_eq!(
        serde_json::from_slice::<Value>(&refused.body).unwrap(),
        json!({"outcome":"image_unavailable","context":null,"session":null,"detail":{"field":"handle"}}),
    );
    assert_pixels(&resolve_image(&planes, &mut supervisor, &same_agent, Some(head), handle).await);
}

#[tokio::test]
async fn replay_and_withdraw_renew_marks_for_the_receiving_scope() {
    use journal::call_records::{
        Begin, CallScope, DispatchEvidence, ReplayAction, ReplayTool, ScopeIdentity, Settlement,
    };
    for (seeded_v4, withdraw) in [(true, false), (true, true), (false, false), (false, true)] {
        let scratch = Scratch::new();
        if seeded_v4 {
            scratch.seed_v4();
        }
        let (mut planes, used) = capture_planes();
        planes.private_content = Arc::new(durable_store(scratch.path()));
        let original = run(&planes, "original-run", 2);
        assert!(codemode::admitted_head_scope(original.codemode_head.as_ref().unwrap()).is_some());
        let now = wall_clock_ms();
        let Begin::Execute(ticket) = planes.calls.begin_tool(
            "reserved:basal",
            "private-replay",
            &original.identity.conversation_key,
            CallScope::Recorded(original.scope.as_ref().map(ScopeIdentity::from_stamp)),
            Default::default(),
            now,
            Some(ReplayTool {
                name: Some(flat_tools::BROWSER_USE.into()),
                agent: Some(original.identity.agent_project_id.clone()),
                action: ReplayAction::UserBrowser {
                    action: "snapshot".into(),
                    capability: Some(browser::SNAPSHOT.into()),
                },
            }),
        ) else {
            panic!("new call")
        };
        let stored = Frame::build(
            FrameType::Response,
            control_flags(),
            2,
            1,
            1,
            serde_json::to_vec(
                &json!({"outcome":"ok","browser":"user","state_text":"retained page"}),
            )
            .unwrap(),
        )
        .unwrap();
        // This fixture constructs the cached page directly, so supply the
        // same site evidence that a live snapshot records before delivery.
        let proof =
            grant_enforcement::reply_release::COLLECTOR.sync_scope(Default::default(), || {
                grant_enforcement::track(&used);
                grant_enforcement::reply_release::mark_page().unwrap()
            });
        planes.calls.settle(
            ticket,
            Settlement::from_reply_with_release(
                &stored,
                DispatchEvidence {
                    committed: true,
                    ..Default::default()
                },
                grant_enforcement::reply_release::Release::Page(proof),
            ),
            now,
        );
        let call = if withdraw {
            json!({"name":"tool.withdraw","arguments":{"call_key":"private-replay"}})
        } else {
            json!({"name":"browser_use","call_key":"private-replay","arguments":{"browser":"user","action":"snapshot"}})
        };
        let (tx, mut rx) = mpsc::channel(8);
        for _ in 0..2 {
            handle_keyed_tool_request(request(2, call.clone()), &tx, &planes)
                .await
                .unwrap();
            let frame = rx.recv().await.unwrap();
            assert_eq!(frame.header.ty, FrameType::Response);
            let answer: Value = serde_json::from_slice(&frame.body).unwrap();
            if withdraw {
                assert_eq!(answer["answer"], "completed");
                assert_eq!(answer["result"]["state_text"], "retained page");
            } else {
                assert_eq!(answer["state_text"], "retained page");
            }
        }
        let document = scratch.document();
        assert_eq!(document["version"], 4);
        assert_eq!(document["heads"], json!({}));
        assert_eq!(document["runs"], json!({}));
        let rows = document["sessions"].as_array().unwrap();
        for (reference, retention) in [("head", "head"), ("original-run", "run")] {
            let row = rows.iter().find(|row| row["ref"] == reference).unwrap();
            assert_eq!(row["owner"], "prefrontal");
            assert_eq!(row["scope_epoch"], 1);
            assert_eq!(row["retention"], retention);
            assert_eq!(row["marks"]["person_browser"]["agent_id"], FIXTURE_AGENT);
        }
        assert_eq!(
            query(&planes, "head").await["sources"],
            json!(["person_browser"])
        );
        assert!(planes
            .private_content
            .state_for_test()
            .1
            .contains(&"original-run".to_owned()));
    }
}

fn marker(scratch: &Scratch) -> PathBuf {
    scratch
        .0
        .join("private-content/private-content-running.json")
}

/// A reply delivered after a failed write must not answer unmarked after a
/// restart that reads a file missing its mark, even after a clean shutdown.
#[tokio::test]
async fn a_failed_write_still_answers_marked_after_a_restart() {
    let scratch = Scratch::new();
    // A directory where the floor file goes makes every write fail.
    std::fs::create_dir_all(scratch.0.join("private-content/format-floor.json")).unwrap();
    let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
    let at = wall_clock_ms();
    let mut store = PrivateContent::open_at(scratch.path(), at);
    store.set_write_deadline(HANG_GUARD);
    store.set_delivery_clock(Arc::new(std::sync::atomic::AtomicU64::new(at)));
    planes.private_content = Arc::new(store);
    reply(
        &planes,
        &scoped("delivered", ScopeKind::Head),
        ReplyPlane::PersonBrowser,
        json!({"state_text":"private page"}),
    )
    .await;
    assert!(!scratch.path().exists());
    assert_eq!(planes.private_content.health(), "unreadable");
    assert_eq!(
        query(&planes, "unrelated").await["sources"],
        json!(ALL_SOURCES)
    );
    planes.private_content.shut_down_cleanly_at(at);
    assert!(marker(&scratch).exists(), "a failed write keeps the marker");
    // The failed mark never reached disk. Discovery, not the age of the
    // failed write, sets the successor's minimum fail-closed window.
    let start = at + 2 * DAY;
    planes.private_content = Arc::new(PrivateContent::open_at(scratch.path(), start));
    assert_eq!(
        query(&planes, "delivered").await["sources"],
        json!(ALL_SOURCES)
    );
    let restarted = &planes.private_content;
    assert_eq!(restarted.health(), "unclean_shutdown");
    for reference in ["delivered", "unrelated"] {
        let stamp = head_stamp(reference, FIXTURE_AGENT);
        for now in [start, start + DAY - 1] {
            assert_eq!(
                restarted.answer_exact_at(&stamp, now)["sources"],
                json!(ALL_SOURCES)
            );
        }
        assert_eq!(
            restarted.answer_exact_at(&stamp, start + DAY)["sources"],
            json!([])
        );
    }
}

async fn write_head_for_restart_test(scratch: &Scratch, planes: &mut Planes, seed: Option<u64>) {
    match seed {
        Some(4) => scratch.seed_v4(),
        Some(3) => {
            std::fs::write(
                scratch.path(),
                json!({"version":3,"heads":{"written":{"person_browser":{
                    "at_ms":wall_clock_ms(),"agent_id":FIXTURE_AGENT
                }}},"runs":{}})
                .to_string(),
            )
            .unwrap();
        }
        None => {}
        Some(other) => panic!("unsupported fixture version {other}"),
    }
    planes.private_content = Arc::new(durable_store(scratch.path()));
    if seed == Some(3) {
        // A bare-ref write exercises persistence without selecting v4.
        planes
            .private_content
            .mark("legacy-control", Retention::Head, Source::SignedInSite)
            .await;
        assert_eq!(scratch.document()["version"], 3);
    } else {
        reply(
            planes,
            &scoped("written", ScopeKind::Head),
            ReplyPlane::PersonBrowser,
            json!({"state_text":"private page"}),
        )
        .await;
        let document = scratch.document();
        assert_eq!(document["version"], 4);
        assert_eq!(document["heads"], json!({}));
        let row = &document["sessions"][0];
        assert_eq!(row["owner"], "prefrontal");
        assert_eq!(row["ref"], "written");
        assert_eq!(row["scope_epoch"], 1);
        assert_eq!(row["retention"], "head");
        assert_eq!(row["marks"]["person_browser"]["agent_id"], FIXTURE_AGENT);
    }
}

/// A process that ends without its shutdown teardown may have delivered marks
/// it never wrote, so the next start answers everything marked for a day.
#[tokio::test]
async fn a_crash_after_successful_writes_still_answers_marked() {
    for seed in [Some(3), Some(4), None] {
        let scratch = Scratch::new();
        let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
        write_head_for_restart_test(&scratch, &mut planes, seed).await;
        assert!(marker(&scratch).exists());
        // No shutdown: the process died.
        let start = wall_clock_ms() + 2 * DAY;
        planes.private_content = Arc::new(PrivateContent::open_at(scratch.path(), start));
        assert_eq!(
            query(&planes, "unmarked-live").await["sources"],
            json!(ALL_SOURCES)
        );
        let restarted = &planes.private_content;
        let written = head_stamp("written", FIXTURE_AGENT);
        let unrelated = head_stamp("unmarked-live", FIXTURE_AGENT);
        for stamp in [&written, &unrelated] {
            for now in [start, start + DAY - 1] {
                assert_eq!(
                    restarted.answer_exact_at(stamp, now)["sources"],
                    json!(ALL_SOURCES)
                );
            }
        }
        assert_eq!(
            restarted.answer_exact_at(&unrelated, start + DAY)["sources"],
            json!([])
        );
        assert_eq!(
            restarted.answer_exact_at(&written, start + DAY)["sources"],
            if seed == Some(3) {
                json!(ALL_SOURCES)
            } else {
                json!(["person_browser"])
            }
        );
    }
}

/// The module's shutdown teardown removes the marker when every mark reached
/// disk, and the next start answers normally.
#[tokio::test]
async fn a_clean_shutdown_removes_the_marker_and_answers_normally() {
    for seed in [Some(3), Some(4), None] {
        let scratch = Scratch::new();
        let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
        write_head_for_restart_test(&scratch, &mut planes, seed).await;
        let teardown = ShutdownTeardown::new(&planes, None, None, None);
        teardown.run_or_join().await;
        assert!(!marker(&scratch).exists());
        planes.private_content = Arc::new(durable_store(scratch.path()));
        assert!(marker(&scratch).exists(), "the new process wrote its own");
        assert_eq!(planes.private_content.health(), "loaded");
        assert_eq!(
            query(&planes, "unmarked-live").await["private_content"],
            false
        );
        assert_eq!(
            query(&planes, "written").await["sources"],
            if seed == Some(3) {
                json!(ALL_SOURCES)
            } else {
                json!(["person_browser"])
            }
        );
    }
}

/// Planes whose store holds one head mark that could not be written, on a disk
/// that works again.
async fn planes_with_an_unwritten_mark(scratch: &Scratch, head: &str) -> Planes {
    let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
    planes.private_content = Arc::new(durable_store(scratch.path()));
    // A directory in the file's place makes the replacing rename fail.
    std::fs::create_dir_all(scratch.path().join("blocked")).unwrap();
    reply(
        &planes,
        &scoped(head, ScopeKind::Head),
        ReplyPlane::DesktopApp,
        json!({"state_text":"app"}),
    )
    .await;
    assert_eq!(planes.private_content.health(), "unreadable");
    std::fs::remove_dir_all(scratch.path()).unwrap();
    planes
}

#[tokio::test]
async fn a_clean_stop_saves_a_mark_whose_write_had_failed() {
    let scratch = Scratch::new();
    let planes = planes_with_an_unwritten_mark(&scratch, "unwritten").await;
    ShutdownTeardown::new(&planes, None, None, None)
        .run_or_join()
        .await;
    // The next start still can't rule out other losses for a day.
    assert!(marker(&scratch).exists());
    let start = wall_clock_ms();
    let restarted = PrivateContent::open_at(scratch.path(), start);
    let unwritten = head_stamp("unwritten", FIXTURE_AGENT);
    let unrelated = head_stamp("unrelated", FIXTURE_AGENT);
    assert_eq!(
        restarted.answer_exact_at(&unrelated, start)["sources"],
        json!(ALL_SOURCES)
    );
    assert_eq!(
        restarted.answer_exact_at(&unrelated, start + DAY)["sources"],
        json!([])
    );
    assert_eq!(
        restarted.answer_exact_at(&unwritten, start + DAY)["sources"],
        json!(["desktop_app"])
    );
}

#[tokio::test]
async fn a_hung_disk_does_not_hold_up_the_stop() {
    let scratch = Scratch::new();
    let planes = planes_with_an_unwritten_mark(&scratch, "unwritten").await;
    planes
        .private_content
        .set_write_deadline(Duration::from_millis(50));
    let (release, hung) = std::sync::mpsc::channel::<()>();
    let hung = std::sync::Mutex::new(hung);
    let (reached, reaches) = std::sync::mpsc::channel();
    *planes.private_content.write_hook.lock().unwrap() = Some(Arc::new(move || {
        reached.send(()).unwrap();
        let _ = hung.lock().unwrap().recv();
    }));
    tokio::time::timeout(
        HANG_GUARD,
        ShutdownTeardown::new(&planes, None, None, None).run_or_join(),
    )
    .await
    .expect("the stop waited for a hung write");
    reaches.try_recv().expect("the write was tried");
    assert!(!scratch.path().exists());
    drop(release);
    planes.private_content.wait_for_writer().await;
}

/// Without its in-use marker a crash could not be noticed, so a process that
/// cannot write one answers everything marked until it can.
#[tokio::test]
async fn a_marker_that_cannot_be_written_fails_closed() {
    let scratch = Scratch::new();
    std::fs::create_dir_all(marker(&scratch).join("blocked")).unwrap();
    let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
    planes.private_content = Arc::new(durable_store(scratch.path()));
    assert_eq!(planes.private_content.health(), "unreadable");
    assert_eq!(
        query(&planes, "unmarked-live").await["sources"],
        json!(ALL_SOURCES)
    );
}

/// A retained reply still marks as signed-in content when the original
/// caller has since replaced the signed-in profile with a clean one.
#[tokio::test]
async fn a_replayed_own_browser_reply_marks_after_the_profile_is_replaced() {
    use journal::call_records::{
        Begin, CallScope, DispatchEvidence, ReplayAction, ReplayTool, ScopeIdentity, Settlement,
    };
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    let caller = scoped("route-a", ScopeKind::Head);
    let agent = &caller.identity.agent_project_id;
    planes
        .signed_in
        .initialize_profile(agent, "default", "uuid-a", true)
        .unwrap();
    planes
        .signed_in
        .record(agent, "default", "https://accounts.example.com")
        .unwrap();
    let now = wall_clock_ms();
    let Begin::Execute(ticket) = planes.calls.begin_tool(
        "reserved:prefrontal",
        "own-replay",
        &caller.identity.conversation_key,
        CallScope::Recorded(caller.scope.as_ref().map(ScopeIdentity::from_stamp)),
        Default::default(),
        now,
        Some(ReplayTool {
            name: Some(flat_tools::BROWSER_USE.into()),
            agent: Some(agent.clone()),
            action: ReplayAction::Plane(browser::SNAPSHOT.into()),
        }),
    ) else {
        panic!("new call")
    };
    let stored = Frame::build(
        FrameType::Response,
        control_flags(),
        2,
        1,
        1,
        serde_json::to_vec(
            &json!({"outcome":"ok","context":{"profile":"default"},"state_text":"signed-in page"}),
        )
        .unwrap(),
    )
    .unwrap();
    planes.calls.settle(
        ticket,
        Settlement::from_reply(
            &stored,
            DispatchEvidence {
                committed: true,
                ..Default::default()
            },
        ),
        now,
    );
    planes
        .signed_in
        .initialize_profile(agent, "default", "uuid-b", true)
        .unwrap();
    assert!(!planes.signed_in.has_login_evidence(agent, "default"));
    planes.routes.insert(3, 1, caller);
    let (tx, mut rx) = mpsc::channel(8);
    handle_keyed_tool_request(
        request(
            3,
            json!({"name":"browser_use","call_key":"own-replay","arguments":{"action":"snapshot"}}),
        ),
        &tx,
        &planes,
    )
    .await
    .unwrap();
    let delivered: Value = serde_json::from_slice(&rx.recv().await.unwrap().body).unwrap();
    assert!(
        delivered.to_string().contains("signed-in page"),
        "{delivered}"
    );
    assert_eq!(
        query(&planes, "route-a").await["sources"],
        json!(["signed_in_site"])
    );
}

/// The production desktop plane delivers replies that violate their schema
/// unchanged, so app text can sit in any field. Only known content-free
/// refusals stay unmarked.
#[tokio::test]
async fn desktop_replies_mark_unless_a_known_content_free_refusal() {
    for (scope, payload) in [
        (
            "app-list",
            json!({"outcome":"ok","apps":[{"name":"Secret Mail","bundle_id":"com.example.mail"}]}),
        ),
        (
            "undeclared-field",
            json!({"outcome":"ok","window_title":"Inbox - private"}),
        ),
        (
            "refusal-with-app",
            json!({"outcome":"refused","reason":"no_grant","matched_app":"Secret Mail"}),
        ),
        ("no-outcome", json!({"note":"anything"})),
        (
            "allowed-outcome-extra-field",
            json!({"outcome":"screen_locked","reason":"screen_locked","matched_app":"Secret Mail"}),
        ),
        (
            "allowed-outcome-extra-detail",
            json!({"outcome":"permission_missing",
                "detail":{"permission":"accessibility","state":"denied","app":"Secret Mail"}}),
        ),
    ] {
        let planes = isolated_test_planes(&Arc::new(HealthState::new()));
        reply(
            &planes,
            &scoped(scope, ScopeKind::Head),
            ReplyPlane::DesktopApp,
            payload,
        )
        .await;
        assert_eq!(
            query(&planes, scope).await["sources"],
            json!(["desktop_app"]),
            "{scope}"
        );
    }
}

/// A readable login store with no record for the profile does not show the
/// profile is clean: a login the agent made by itself is never recorded.
#[tokio::test]
async fn own_content_from_a_profile_without_a_login_record_marks() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    let mut facts = scoped("unrecorded", ScopeKind::Head);
    facts.identity.agent_project_id = "unrecorded-agent".into();
    reply(
        &planes,
        &facts,
        ReplyPlane::OwnBrowser,
        json!({"state_text":"page"}),
    )
    .await;
    assert_eq!(
        query(&planes, "unrecorded").await["sources"],
        json!(["signed_in_site"])
    );
}
