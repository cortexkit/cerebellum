use super::support;

use std::sync::Arc;

use cerebellum::computer_capability::{
    servable, ComputerPlane, ResultSchemaEnforcement, ServeContext,
};
use cerebellum::computer_grants::ConsentContext;
use cerebellum::management::ManagementPlane;
use cerebellum_computer::app_state::source::{ElementFacts, RawElement};
use cerebellum_computer::capture::InMemoryCaptureBackend;
use cerebellum_core::activity::ActivityLog;
use cerebellum_core::clock::FakeClock;
use cerebellum_core::journal::JournalIdentity;
use serde_json::{json, Value};
use support::computer::{
    activity_rows, facts, grant, granted_management, identity, live_permissions, no_relay, Desk,
    DeskElement, GRANTEE, TARGET_BUNDLE_ID,
};

include!("point_action_fixture.rs");

type Plane<D = cerebellum_computer::platform::UnsupportedPlatformDriver> =
    ComputerPlane<InMemoryCaptureBackend, D>;

fn plane(desk: &Desk) -> Plane {
    ComputerPlane::with_result_schema_enforcement(ResultSchemaEnforcement::Withhold)
        .with_permission_liveness(live_permissions())
        .with_app_state_source(desk.source())
        .with_image_freshness_source(Arc::new(VisibleFixture))
}

async fn serve_as<D: cerebellum_computer::platform::PlatformDriver + 'static>(
    plane: &Plane<D>,
    management: &Arc<ManagementPlane>,
    identity: JournalIdentity,
    consent: ConsentContext,
    name: &str,
    arguments: Value,
    backend: InMemoryCaptureBackend,
) -> Value {
    let clock = FakeClock::new();
    plane
        .serve(
            servable(name).expect("the capability is served"),
            &arguments,
            ServeContext {
                cancel: cerebellum::CancelHandle::for_uninterruptible_probe(),
                grantee: GRANTEE,
                identity,
                apps: &management.apps,
                consent,
                clock: &clock,
                now_ms: 10,
            },
            move |_| backend,
        )
        .await
        .unwrap_or_else(|error| panic!("{name} replied outside its row: {error:?}"))
}

async fn serve(
    plane: &Plane,
    management: &Arc<ManagementPlane>,
    name: &str,
    arguments: Value,
) -> Value {
    serve_as(
        plane,
        management,
        identity(),
        no_relay(),
        name,
        arguments,
        InMemoryCaptureBackend::default(),
    )
    .await
}

/// A window with a Send button, a label that cannot be pressed and a text
/// field, and a menu bar whose File menu holds a Log Out item. The Log Out
/// item is numbered but never shown, which is what makes a press on its id a
/// press on a session-ending item.
fn window_and_menus() -> Vec<RawElement> {
    vec![
        RawElement::fixture(1, "AXWindow")
            .titled("Chat")
            .with_children(vec![
                RawElement::fixture(10, "AXButton").titled("Send"),
                RawElement::fixture(11, "AXStaticText").titled("Hello"),
                RawElement::fixture(12, "AXTextField").titled("Composer"),
            ]),
        RawElement::fixture(30, "AXMenuBar").with_children(vec![
            RawElement::fixture(31, "AXMenuBarItem").titled("Apple"),
            RawElement::fixture(32, "AXMenuBarItem")
                .titled("File")
                .with_children(vec![RawElement::fixture(33, "AXMenu").with_children(vec![
                    RawElement::fixture(34, "AXMenuItem").titled("Log Out Jane…"),
                    RawElement::fixture(35, "AXMenuItem").titled("Save"),
                ])]),
        ]),
    ]
}

fn desk() -> Desk {
    let desk = Desk::new(window_and_menus())
        .with_element(
            10,
            DeskElement {
                facts: facts("AXButton", &["AXPress", "AXShowMenu"]),
                ..DeskElement::default()
            },
        )
        .with_element(
            11,
            DeskElement {
                facts: facts("AXStaticText", &["AXScrollToVisible", "Name:open\nfake"]),
                ..DeskElement::default()
            },
        )
        .with_element(
            12,
            DeskElement {
                facts: ElementFacts {
                    value_settable: true,
                    selected_text_settable: true,
                    ..facts("AXTextField", &[])
                },
                value: Some("hello world".into()),
                selection: Some((5, 0)),
                applies_writes: true,
                ..DeskElement::default()
            },
        );
    desk.state()
        .window_frames
        .insert(77, [100.0, 50.0, 1000.0, 600.0]);
    desk
}

/// The ids of a read, by the label that follows each.
fn id_of(tree: &str, needle: &str) -> String {
    tree.lines()
        .find(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("no line with {needle} in\n{tree}"))
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

async fn read_with_image(plane: &Plane, management: &Arc<ManagementPlane>) -> String {
    let reply = serve_as(
        plane,
        management,
        identity(),
        no_relay(),
        "computer.read_state",
        json!({"target": TARGET_BUNDLE_ID, "include_image": true}),
        capturing(),
    )
    .await;
    reply["image"]["image_id"]
        .as_str()
        .unwrap_or_else(|| panic!("no image in {reply}"))
        .to_string()
}

fn effects(activity: &ActivityLog, what: &str) -> Vec<Value> {
    let rows = activity_rows(activity);
    rows.iter()
        .filter(|row| {
            row["what"] == what
                || row["do"] == "end"
                    && rows.iter().any(|begin| {
                        begin["what"] == what && begin["do"] == "begin" && begin["id"] == row["id"]
                    })
        })
        .cloned()
        .collect()
}

fn begins(activity: &ActivityLog, what: &str) -> Vec<Value> {
    effects(activity, what)
        .into_iter()
        .filter(|row| row["do"] == "begin")
        .collect()
}
