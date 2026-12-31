//! Catalog contract on a supplied assignment, not a way to turn on a reader.
//! The live list and dispatch table do not use these fixtures.

use super::*;
use crate::mail_address::assigned_tool::{self, CAPABILITY, NAME};
use crate::tool_dispatch::assigned_mail::caller;
use cerebellum_core::identity::{codemode_carrier_candidate, PairedDevice};
use subc_protocol::scope::{ParentState, ScopeAttributes, ScopeKind, ScopeParent, ScopeStamp};
use subc_protocol::{BindIdentity, Principal, RouteTarget};

const AGENT: &str = "agent_00000000000000aa";
const GUIDE_HASH: &str = "c5dd96b0bbc746205f3f0be86f9cb1fe23f6b117d0a73b0144157983f7c63b8e";
const ALL: [&str; 4] = ["ability_use", "browser_use", "computer_use", "mail_apple"];

fn principal(module: &str) -> Principal {
    Principal::Reserved {
        module_id: module.into(),
    }
}

fn route(module: &str, stamp: ScopeStamp) -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        &BindIdentity::new("test", "chat"),
        Some(principal(module)),
        None,
        None,
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
    .with_scope(Some(stamp))
}

fn head() -> AcceptedBindFacts {
    let stamp = ScopeStamp::new(principal("prefrontal"), "chat", 7, ScopeKind::Head)
        .with_owner_authorized(true)
        .with_attributes(
            ScopeAttributes::new()
                .with_agent_id(Some(AGENT.into()))
                .with_delegates(true),
        );
    route("prefrontal", stamp)
}

fn program(planes: &Planes, head: &AcceptedBindFacts) -> AcceptedBindFacts {
    planes.routes.insert(10, 1, head.clone());
    let stamp = ScopeStamp::new(principal("prefrontal"), "program", 1, ScopeKind::Ephemeral)
        .with_owner_authorized(true)
        .with_attributes(
            ScopeAttributes::new()
                .with_agent_id(Some(AGENT.into()))
                .with_run_id(Some("program".into())),
        )
        .with_parent(Some(ScopeParent::new(principal("prefrontal"), "chat", 7)))
        .with_parent_state(Some(ParentState::Linked));
    let mut run = route("basal", stamp.clone());
    run.call_mode = CallMode::Codemode;
    assert!(codemode_carrier_candidate(
        &stamp,
        &run.principal,
        &run.call_mode
    ));
    run.with_codemode_head(&planes.routes.run_head(&stamp).unwrap())
}

fn sample(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    active: Option<&str>,
    params: &Value,
) -> Value {
    let arguments = json!({"params":params});
    catalog(arguments.as_object().unwrap(), || {
        let mut tools = definitions(
            &[crate::browser::NAVIGATE.into()],
            &["computer.wait".into()],
        );
        if caller(planes, facts).is_some_and(|id| Some(id) == active) {
            tools.push((*assigned_mail_definition()).clone());
        }
        tools
    })
    .unwrap()
}

fn check(reply: &Value, visible: bool) {
    let answer: CatalogAnswer = serde_json::from_value(reply.clone()).unwrap();
    check_capability_guides(&answer).unwrap();
    let named: Vec<_> = answer
        .tools
        .iter()
        .filter(|tool| tool.name == NAME)
        .collect();
    let tagged: Vec<_> = answer
        .tools
        .iter()
        .filter(|tool| tool.capabilities.iter().any(|tag| tag == CAPABILITY))
        .collect();
    assert_eq!(named.len(), usize::from(visible));
    assert_eq!(tagged.len(), named.len());
    assert_eq!(answer.generation, answer.catalog_digest);
    if visible {
        assert_eq!(tagged[0].name, "mail_apple");
        assert_eq!(
            named[0].modes.as_deref(),
            Some(&[CallMode::Classic, CallMode::Codemode][..])
        );
        assert_eq!(named[0].input_schema, assigned_tool::definition().schema);
        let guide = &answer.capability_guides["mail.read/v1"];
        assert!(guide.sections.is_empty());
        assert_eq!(manifest::sha256_hex(guide.guide.as_bytes()), GUIDE_HASH);
    } else {
        assert!(!answer.capability_guides.contains_key(CAPABILITY));
    }
}

async fn role(planes: &Planes, run: &AcceptedBindFacts) -> Value {
    planes.routes.insert(11, 1, run.clone());
    let request = json!({"name":ops::ROLE_DESCRIBE,"arguments":{}});
    let frame = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        11,
        1,
        7,
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    let (writer, mut rx) = mpsc::channel(8);
    crate::handle_frame_for_test(frame, &writer, planes)
        .await
        .unwrap();
    let reply = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.header.corr, 7);
    assert_eq!(reply.header.ty, FrameType::Response);
    let response: Value = serde_json::from_slice(&reply.body).unwrap();
    let description: RoleDescribe = serde_json::from_value(response.clone()).unwrap();
    let major = description.major(PROVIDES).unwrap();
    assert!(major.serves(ops::ROLE_DESCRIBE) && major.serves(ops::TOOL_CATALOG));
    json!({"case":"role", "request":request, "response":response})
}

#[tokio::test]
async fn discovery_and_program_selections_carry_the_same_guide() {
    let planes = Planes::with_browser_config_journaling(
        Arc::new(HealthState::new()),
        None,
        JournalPersistence::Isolated,
    );
    let head = head();
    let run = program(&planes, &head);
    let mut captures = vec![role(&planes, &run).await];
    let discovery = sample(&planes, &head, Some(AGENT), &json!({}));
    check(&discovery, true);
    assert_eq!(discovery["capability_guides"].as_object().unwrap().len(), 1);
    for (name, facts, params, count, visible) in [
        ("discovery", &head, json!({}), 4, true),
        ("all", &run, json!({"tools":ALL,"direct":ALL}), 4, true),
        (
            "all-omit",
            &run,
            json!({"tools":ALL,"direct":ALL,"tools_missing":"omit"}),
            4,
            true,
        ),
        (
            "mail-only",
            &run,
            json!({"tools":[NAME],"direct":[NAME],"tools_missing":"omit"}),
            1,
            true,
        ),
        (
            "mail-among-four",
            &run,
            json!({"tools":ALL,"direct":[NAME],"tools_missing":"omit"}),
            1,
            true,
        ),
        (
            "not-selected",
            &run,
            json!({"tools":ALL,"direct":["ability_use"],"tools_missing":"omit"}),
            1,
            false,
        ),
    ] {
        let answer = sample(&planes, facts, Some(AGENT), &params);
        check(&answer, visible);
        assert_eq!(answer["tools"].as_array().unwrap().len(), count);
        assert_eq!(answer, sample(&planes, &head, Some(AGENT), &params));
        captures.push(json!({"case":name, "request":{"name":"tool.catalog","arguments":{"params":params}},"response":answer}));
    }
    let unserved = sample(&planes, &head, None, &json!({}));
    check(&unserved, false);
    assert_ne!(unserved["generation"], discovery["generation"]);
    assert!(unserved.get("capability_guides").is_none());
    let request = json!({"tools":ALL,"direct":ALL,"tools_missing":"omit"});
    let after = sample(&planes, &run, None, &request);
    check(&after, false);
    assert_eq!(after["omitted"], json!([NAME]));
    captures.push(json!({"case":"no-assignment","request":{"name":"tool.catalog","arguments":{"params":request}},"response":after}));
    if let Some(path) = std::env::var_os("CEREBELLUM_ASSIGNED_CATALOG_CAPTURE") {
        std::fs::write(path, serde_json::to_vec(&captures).unwrap()).unwrap();
    }
}

#[test]
fn a_route_cannot_select_another_fonsos_reader() {
    let planes = Planes::with_browser_config_journaling(
        Arc::new(HealthState::new()),
        None,
        JournalPersistence::Isolated,
    );
    let head = head();
    let run = program(&planes, &head);
    let test = |facts: &AcceptedBindFacts, active: Option<&str>, shown| {
        check(&sample(&planes, facts, active, &json!({})), shown);
    };
    test(&head, Some(AGENT), true);
    test(&run, Some(AGENT), true);
    test(&head, Some("agent_00000000000000bb"), false);
    test(&head, None, false);
    let exclude = |change: fn(&mut AcceptedBindFacts)| {
        let mut other = head.clone();
        change(&mut other);
        test(&other, Some(AGENT), false);
    };
    exclude(|f| f.scope.as_mut().unwrap().kind = ScopeKind::Worker);
    exclude(|f| f.scope.as_mut().unwrap().kind = ScopeKind::Ephemeral);
    exclude(|f| f.scope.as_mut().unwrap().owner_authorized = false);
    exclude(|f| f.scope = None);
    exclude(|f| f.principal = Some(Principal::Direct));
    exclude(|f| f.principal = None);
    exclude(|f| f.paired_device = Some(PairedDevice::App));
    exclude(|f| f.call_mode = CallMode::Flow);
    exclude(|f| f.flow_id = Some("flow".into()));
    exclude(|f| f.session_kind_attested = false);
    exclude(|f| f.identity.agent_project_id.clear());
    planes.routes.remove(10, 1);
    test(&run, Some(AGENT), false);
    assert_eq!(
        definition_for_call(&planes, NAME, true).is_some(),
        cfg!(mail_source_reviewed)
    );
    assert_eq!(
        catalog_tools(&planes).iter().any(|tool| tool.name == NAME),
        cfg!(mail_source_reviewed)
    );
}

/// Programs resolve a selection against the registration as well as the
/// caller's catalog. Assignment changes affect only the latter.
#[test]
fn the_provider_declares_the_same_schema_before_and_after_assignment() {
    use subc_protocol::manifest::{ExecutionMode, ModuleManifest, ProviderRole};

    let planes = Planes::with_browser_config_journaling(
        Arc::new(HealthState::new()),
        None,
        JournalPersistence::Isolated,
    );
    let run = program(&planes, &head());
    let params = json!({"tools":ALL,"direct":ALL,"tools_missing":"omit"});
    for browser in [true, false] {
        let ordinary = manifest::build_with_browser_config("cerebellum", browser);
        let declared = |m: &ModuleManifest| {
            m.provides
                .iter()
                .flat_map(|role| match role {
                    ProviderRole::ToolProvider { tools, .. } => tools.as_slice(),
                    _ => &[],
                })
                .filter(|tool| tool.name == NAME)
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(
            declared(&ordinary).len(),
            usize::from(cfg!(mail_source_reviewed))
        );
        let provider = manifest::assigned_provider_sample(browser);
        let bytes = serde_json::to_vec(&provider).unwrap();
        let read: ModuleManifest = serde_json::from_slice(&bytes).unwrap();
        let tools = declared(&read);
        let [tool] = tools.as_slice() else {
            panic!("expected one assigned reader")
        };
        assert_eq!(tool.execution_mode, ExecutionMode::Pure);
        for owner in [None, Some(AGENT), None] {
            let reply = sample(&planes, &run, owner, &params);
            check(&reply, owner.is_some());
            let answer: CatalogAnswer = serde_json::from_value(reply).unwrap();
            let selected = answer.tools.iter().find(|t| t.name == tool.name);
            if owner.is_some() {
                let selected = selected.unwrap();
                assert_eq!(selected.input_schema, tool.schema);
                assert_eq!(selected.schema_digest, schema_digest(&tool.schema).unwrap());
            } else {
                assert!(selected.is_none());
            }
        }
        assert_eq!(
            serde_json::to_vec(&manifest::assigned_provider_sample(browser)).unwrap(),
            bytes
        );
        if !browser {
            if let Some(path) = std::env::var_os("CEREBELLUM_ASSIGNED_DECLARATION_CAPTURE") {
                std::fs::write(path, serde_json::to_vec(tool).unwrap()).unwrap();
            }
        }
    }
}

#[tokio::test]
async fn served_mail_catalog_and_guide_are_build_facts() {
    let planes = Planes::with_browser_config_journaling(
        Arc::new(HealthState::new()),
        None,
        JournalPersistence::Isolated,
    );
    let run = program(&planes, &head());
    planes.routes.insert(11, 1, run);
    let params = json!({"tools":[NAME],"direct":[NAME],"tools_missing":"omit"});
    let request = json!({"name":ops::TOOL_CATALOG,"arguments":{"params":params}});
    let frame = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        11,
        1,
        7,
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    let (writer, mut rx) = mpsc::channel(8);
    crate::handle_frame_for_test(frame, &writer, &planes)
        .await
        .unwrap();
    let reply = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.header.corr, 7);
    assert_eq!(reply.header.ty, FrameType::Response);
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    let keyed = cfg!(mail_source_reviewed);
    check(&body, keyed);
    if keyed {
        assert_eq!(body, sample(&planes, &head(), Some(AGENT), &params));
    } else {
        assert_eq!(body["omitted"], json!([NAME]));
    }
}
