use super::*;
use crate::{
    private_content_marks_tests::{
        bind_tool_scope, exact_scope, head_stamp, program_stamp, query_scopes, query_wire,
        Supervisor,
    },
    HealthState,
};

fn planes() -> Planes {
    Planes::new(Arc::new(HealthState::new()))
}

#[tokio::test]
async fn moved_agents_new_scope_is_marked_only_after_import() {
    let planes = planes();
    let moved = head_stamp("new-scope", "agent-x");
    let other = head_stamp("other-scope", "agent-y");
    planes.routes.insert(2, 1, bind_tool_scope(&moved));
    assert_eq!(
        query_scopes(&planes, &moved, None).await,
        json!({"private_content":false,"sources":[]})
    );
    assert!(
        planes
            .private_content
            .import_agent("agent-x", &BTreeSet::from([Source::SignedInSite]))
            .await
    );
    assert_eq!(
        query_scopes(&planes, &moved, None).await,
        json!({"private_content":true,"sources":["signed_in_site"]})
    );
    planes.routes.insert(3, 1, bind_tool_scope(&other));
    assert_eq!(
        query_scopes(&planes, &other, None).await["private_content"],
        false
    );
}

#[tokio::test]
async fn an_unknown_scope_needs_supervisor_proof_even_when_the_store_is_empty() {
    let planes = planes();
    let unknown = exact_scope(&head_stamp("unknown", "agent-x"));
    let mut supervisor = Supervisor::connect(&planes);
    for imported in [
        None,
        Some(BTreeSet::new()),
        Some(BTreeSet::from([Source::DesktopApp])),
    ] {
        if let Some(sources) = imported {
            assert!(
                planes
                    .private_content
                    .import_agent("agent-x", &sources)
                    .await
            );
        }
        let result = supervisor
            .run(
                &[(unknown.clone(), None)],
                query_wire(&planes, &unknown, None),
            )
            .await;
        assert_eq!(
            result,
            json!({"private_content":true,"sources":["person_browser","desktop_app","signed_in_site"]})
        );
    }
}

#[tokio::test]
async fn daemon_described_agent_and_named_parent_use_imported_marks() {
    let planes = planes();
    planes
        .private_content
        .import_agent("agent-x", &BTreeSet::from([Source::DesktopApp]))
        .await;
    let head = head_stamp("new-scope", "agent-x");
    let reply = query_scopes(&planes, &head, None).await;
    assert_eq!(
        reply,
        json!({"private_content":true,"sources":["desktop_app"]})
    );
    let parent = head_stamp("parent", "agent-x");
    let other = program_stamp("other-run", "agent-y", &parent);
    assert_eq!(
        query_scopes(&planes, &other, Some(&parent)).await,
        json!({"private_content":true,"sources":["person_browser","desktop_app","signed_in_site"]})
    );
    let child = program_stamp("run", "agent-x", &parent);
    let response = query_scopes(&planes, &child, Some(&parent)).await;
    assert_eq!(response["sources"], json!(["desktop_app"]));
}

#[tokio::test]
async fn unattributed_import_projects_to_the_closed_query_source_set() {
    let planes = planes();
    let scope = head_stamp("new", "agent-x");
    planes.routes.insert(2, 1, bind_tool_scope(&scope));
    planes
        .private_content
        .import_agent("agent-x", &BTreeSet::from([Source::Unattributed]))
        .await;
    let reply = query_scopes(&planes, &scope, None).await;
    assert_eq!(
        serde_json::to_string(&reply).unwrap(),
        r#"{"private_content":true,"sources":["person_browser","desktop_app","signed_in_site"]}"#
    );
    assert_eq!(
        planes.private_content.export_agent("agent-x"),
        BTreeSet::from([Source::Unattributed])
    );
}
