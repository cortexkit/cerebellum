use super::*;

fn retained_rows() -> Vec<AgentGrant> {
    let mut rows = Vec::new();
    for (suffix, holder, expiry) in [
        ("head", head("agent-alf"), None),
        ("one", worker("worker-one"), Some(END)),
        ("two", worker("worker-two"), Some(END)),
    ] {
        rows.push(row(
            &format!("app-{suffix}"),
            holder.clone(),
            GrantSubject::App("editor".into()),
            expiry,
            &format!("app-{suffix}"),
        ));
        for (target, prefix) in [
            (BrowserTarget::AgentProfile, "profile"),
            (BrowserTarget::UserBrowser, "user"),
        ] {
            let mut site = row(
                &format!("{prefix}-{suffix}"),
                holder.clone(),
                GrantSubject::Domain("example.com".into()),
                expiry,
                &format!("{prefix}-{suffix}"),
            );
            site.browser_target = Some(target);
            rows.push(site);
        }
    }
    rows.push(row(
        "other-app",
        head("other"),
        GrantSubject::App("editor".into()),
        None,
        "other-card",
    ));
    rows.push(row(
        "temporary-app",
        head("agent-alf"),
        GrantSubject::App("temporary".into()),
        Some(END),
        "temporary-card",
    ));
    rows.push(row(
        "whole",
        head("agent-alf"),
        GrantSubject::WholeComputer,
        None,
        "whole-card",
    ));
    rows
}
fn ids(store: &AgentGrants) -> Vec<String> {
    let mut ids: Vec<_> = store
        .live_rows(None, NOW)
        .unwrap()
        .into_iter()
        .map(|row| row.id)
        .collect();
    ids.sort();
    ids
}
fn app_row(agent: &str) -> Value {
    json!({"grantee":agent,"bundle_identity":"editor","created_at_ms":1_000_000})
}

/// Removing one agent's permissions leaves its workers' and every other
/// agent's rows alone.
#[tokio::test]
async fn removing_one_agents_rows_leaves_every_other_row_alone() {
    let (planes, store, _, backend) = fixture(retained_rows());
    let apps = planes.management.apps.computer_grants();
    assert_eq!(
        apps.list(),
        json!({"grants":[app_row("agent-alf"),app_row("other")],"other_machine_grants":[],"unbound_grants":[],"store":{"state":"loaded"}})
    );
    let before = backend.load().unwrap();
    assert_eq!(
        apps.revoke("agent-alf", "editor", true),
        json!({"outcome":"would_revoke","records":1})
    );
    assert_eq!(backend.load().unwrap(), before);
    assert_eq!(
        apps.revoke("agent-alf", "editor", false),
        json!({"outcome":"revoked","records":1})
    );
    assert_eq!(
        ids(&store),
        [
            "app-one",
            "app-two",
            "other-app",
            "profile-head",
            "profile-one",
            "profile-two",
            "temporary-app",
            "user-head",
            "user-one",
            "user-two",
            "whole"
        ]
    );
    assert_eq!(
        apps.revoke("agent-alf", "temporary", true),
        json!({"outcome":"grant_not_found"})
    );
    for id in ["profile-head", "profile-one", "profile-two"] {
        assert_eq!(
            call(&planes, aggregator(), REVOKE, json!({"id":id}))
                .await
                .1,
            json!({"outcome":"revoked"}),
            "{id}"
        );
    }
    assert_eq!(
        ids(&store),
        [
            "app-one",
            "app-two",
            "other-app",
            "temporary-app",
            "user-head",
            "user-one",
            "user-two",
            "whole"
        ]
    );
}

/// Four operations that listed and revoked an agent's permissions for any
/// program of the same user no longer exist. Nobody reaches them, the
/// recognised desktop app and Approvals included: each caller gets the refusal
/// it gets for a name that was never served.
#[tokio::test]
async fn the_removed_grant_operations_are_unknown_to_every_caller() {
    let (planes, _, _, backend) = fixture(retained_rows());
    let before = backend.load().unwrap();
    let mut desktop = facts(Principal::Direct);
    desktop.operator_app = Some(subc_protocol::peer::OperatorApp::new("alfonso-desktop", 42));
    for (caller, facts, code) in [
        ("direct", facts(Principal::Direct), "unknown_method"),
        ("desktop app", desktop, "unknown_method"),
        ("Approvals", aggregator(), "principal_denied"),
    ] {
        let invented = "grants.never_served";
        let (_, expected) = call(&planes, facts.clone(), invented, json!({})).await;
        assert_eq!(expected["code"], code, "{caller}: {expected}");
        for (method, params) in [
            ("computer.list_app_grants", json!({})),
            (
                "computer.revoke_app_grant",
                json!({"grantee":"agent-alf","bundle_identity":"editor"}),
            ),
            ("browser.revoke_grant", json!({"agent_id":"agent-alf"})),
            ("grants.list", json!({"agent_id":"agent-alf"})),
        ] {
            assert!(!management::OPERATIONS.contains(&method), "{method}");
            let (ty, reply) = call(&planes, facts.clone(), method, params).await;
            assert_eq!(ty, FrameType::Error, "{caller} {method}: {reply}");
            let renamed = expected.to_string().replace(invented, method);
            assert_eq!(reply.to_string(), renamed, "{caller} {method}");
            assert_eq!(backend.load().unwrap(), before, "{caller} {method}");
        }
    }
}

fn worker_facts() -> AcceptedBindFacts {
    let mut stamp = crate::cingulate_client::worker_vectors::worker_stamp();
    stamp.scope_ref = "worker-one".into();
    AcceptedBindFacts::from_bind(&subc_protocol::BindIdentity::new("test", "worker"), crate::session_caller_principal_for_test(), Some(&json!({"agentProjectId":"agent-alf","sessionKind":"subagent","effectiveCapabilityScope":["*"]})), None, &RouteTarget::ManagementSurface { module_id:"cerebellum".into() }).with_scope(Some(stamp))
}

#[tokio::test]
async fn retained_self_revoke_only_removes_callers_rows_on_the_called_target() {
    let (planes, store, _, _) = fixture(retained_rows());
    let mut description = crate::permission_scope_dispatch::test_support::live_head();
    description["scope"]["attributes"]["agent_id"] = json!("agent-alf");
    crate::permission_scope_dispatch::test_support::describe(&planes, description);
    assert_eq!(
        call(
            &planes,
            worker_facts(),
            management::REVOKE_ACCESS,
            json!({"domain":"example.com"})
        )
        .await
        .1,
        json!({"outcome":"revoked","revoked":1})
    );
    assert_eq!(
        ids(&store),
        [
            "app-head",
            "app-one",
            "app-two",
            "other-app",
            "profile-head",
            "profile-two",
            "temporary-app",
            "user-head",
            "user-one",
            "user-two",
            "whole"
        ]
    );
}

/// Session routes that name `agent-alf` without its authority: one whose agent
/// the daemon never attested, and one that names the agent but may not act for
/// it.
fn routes_without_the_named_agents_authority() -> [(&'static str, AcceptedBindFacts); 2] {
    let route = AcceptedBindFacts::from_bind(
        &subc_protocol::BindIdentity::new("test", "session"),
        crate::session_caller_principal_for_test(),
        Some(&json!({"agentProjectId":"agent-alf","sessionKind":"primary"})),
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    );
    assert_eq!(route.identity.agent_project_id, "agent-alf");
    assert!(route.agent_project_id_attested && route.acts_as_agent);
    let mut unattested = route.clone();
    unattested.agent_project_id_attested = false;
    let mut no_delegation = route;
    no_delegation.acts_as_agent = false;
    [
        ("unattested", unattested),
        ("without delegation", no_delegation),
    ]
}

async fn assert_revoke_needs_the_agents_authority(planes: &Planes, rows: impl Fn() -> usize) {
    let before = rows();
    assert!(before > 0, "the named agent holds access to lose");
    for (name, route) in routes_without_the_named_agents_authority() {
        for params in [json!({}), json!({"domain":"example.com"})] {
            let (ty, reply) = call(
                planes,
                route.clone(),
                management::REVOKE_ACCESS,
                params.clone(),
            )
            .await;
            assert_eq!(ty, FrameType::Response, "{name} {params}: {reply}");
            assert_eq!(
                reply["outcome"], "agent_not_attested",
                "{name} {params}: {reply}"
            );
            assert_eq!(reply["revoked"], 0, "{name} {params}: {reply}");
            assert_eq!(rows(), before, "{name} {params}: rows were removed");
        }
    }
}

#[tokio::test]
async fn self_revoke_without_the_agents_authority_is_refused_and_keeps_its_rows() {
    let (planes, store, _, _) = fixture(retained_rows());
    assert!(planes.management.websites.unified_agent_grants().is_some());
    assert_revoke_needs_the_agents_authority(&planes, || ids(&store).len()).await;
}

/// A running module always has the unified store. A management plane built
/// without one keeps browser access in `StandingBrowserGrants`, whose rows are
/// found by the agent's name alone, so there the check is all that protects them.
#[tokio::test]
async fn self_revoke_without_the_unified_store_needs_the_agents_authority_too() {
    use crate::browser_standing_grants::{
        InMemoryStandingGrantStorage, StandingBrowserGrants, StandingSubject,
    };
    let standing = Arc::new(StandingBrowserGrants::open(
        Arc::new(InMemoryStandingGrantStorage::new()),
        Some(MACHINE.into()),
    ));
    standing
        .record(
            "agent-alf",
            StandingSubject::Domain("example.com".into()),
            3,
            vec![],
            None,
            "card",
        )
        .unwrap();
    let (mut planes, _, _, _) = fixture(vec![]);
    let mut management = management::ManagementPlane::new(Arc::new(Apps));
    management.websites = management
        .websites
        .with_standing_browser_grants(standing.clone());
    planes.management = Arc::new(management);
    assert!(planes.management.websites.unified_agent_grants().is_none());
    assert_revoke_needs_the_agents_authority(&planes, || standing.live_rows("agent-alf").len())
        .await;
}
