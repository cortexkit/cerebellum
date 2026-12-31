//! GNOME comes with its accessibility support off, and then an open app can be
//! missing from everything this module reads.

use cerebellum_linux::atspi::fixture::SwitchReading;

use super::*;

const LISTED: &str = "Some open apps can't be seen because the desktop's accessibility support is off. Call `open_app` for the app you want. If the person still has to allow it, their yes also switches the support on. If they already did, open_app says what they can do.";
const REFUSED: &str = "The app isn't open, or it can't be seen because the desktop's accessibility support is off. Call `open_app` for the app you want. If the person still has to allow it, their yes also switches the support on. If they already did, open_app says what they can do.";

/// The words an agent reads for this reply.
fn shown(reply: &Value) -> String {
    let encoded = cerebellum::for_tests::encode_tool_result(reply.clone()).unwrap();
    let encoded: Value = serde_json::from_slice(&encoded).unwrap();
    encoded["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn a_missing_app_is_explained_only_when_accessibility_support_is_off() {
    for reading in [
        Some(SwitchReading::On),
        Some(SwitchReading::Off),
        Some(SwitchReading::Unreadable),
        Some(SwitchReading::Slow),
        // A desktop without the service.
        None,
    ] {
        let off = reading == Some(SwitchReading::Off);
        let bus = TestAtspiBus::start().await;
        let _editor = bus.app("Semantic Editor").await;
        let switch = match reading {
            Some(reading) => Some(bus.serve_accessibility_switch(reading).await),
            None => None,
        };
        // The stand-in serves the session bus and the accessibility bus in one.
        let (planes, _) = rig_with(
            SessionKind::Wayland,
            bus.selected.clone(),
            false,
            Environment::from([(
                "DBUS_SESSION_BUS_ADDRESS".into(),
                bus.selected.address.clone(),
            )]),
            false,
            |_| {},
        );

        let found = wire(&planes, "list_apps", json!({"text_filter":"semantic"})).await;
        assert!(state_text(&found).contains("Semantic Editor"), "{found}");
        assert!(found.get("remedy").is_none(), "{found}");
        if let Some(switch) = &switch {
            assert_eq!(switch.reads(), 0, "nothing was missing, so nothing to ask");
        }

        let started = std::time::Instant::now();
        let missing = wire(&planes, "list_apps", json!({"text_filter":"firefox"})).await;
        let refused = wire(&planes, "read_state", json!({"target":"Firefox"})).await;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{reading:?} held the replies back"
        );
        if let Some(switch) = &switch {
            assert_eq!(switch.reads(), 2, "{reading:?}");
        }

        assert_eq!(state_text(&missing).contains(LISTED), off, "{missing}");
        assert_eq!(
            missing.get("remedy"),
            off.then(|| json!(LISTED)).as_ref(),
            "{reading:?}"
        );
        assert_eq!(shown(&missing).contains(LISTED), off, "{reading:?}");

        let words = shown(&refused);
        if off {
            assert_eq!(refused["outcome"], "not_running", "{refused}");
            assert_eq!(refused["remedy"], REFUSED);
            // That's only what the reading suggests while apps are hidden.
            assert!(!words.contains("Not running."), "{words}");
        } else {
            // Nothing says that an app of this name exists, so the agent looks
            // at the list instead of starting it.
            assert_eq!(refused["outcome"], "no_running_app_named", "{refused}");
            assert!(words.contains("list_apps"), "{words}");
        }
        assert_eq!(words.contains(REFUSED), off, "{words}");
    }
}

async fn assert_partial_running_name_is_refused(target: &str) {
    let bus = TestAtspiBus::start().await;
    let _editor = bus.app("Semantic Editor").await;
    let (planes, _) = rig_with(
        SessionKind::Wayland,
        bus.selected.clone(),
        false,
        Environment::new(),
        false,
        |_| {},
    );

    let exact = wire_observing_consent(
        &planes,
        "read_state",
        json!({"target":"  sEmAnTiC eDiToR  "}),
        || {},
    )
    .await;
    assert!(state_text(&exact).contains("Message"), "{exact}");

    let partial = wire(&planes, "read_state", json!({"target":target})).await;
    assert_eq!(partial["outcome"], "no_running_app_named", "{partial}");
    let pid = std::process::id();
    let id = format!("fixture-{pid}.desktop");
    assert_eq!(
        partial["candidates"],
        json!([{"name": id, "bundle_identity": id, "pid": pid}]),
        "{partial}"
    );
}

#[tokio::test]
async fn a_unique_name_prefix_cannot_select_an_open_app() {
    assert_partial_running_name_is_refused("Semant").await;
}

#[tokio::test]
async fn a_unique_word_inside_a_name_cannot_select_an_open_app() {
    assert_partial_running_name_is_refused("Editor").await;
}

#[tokio::test]
async fn a_blocked_running_app_keeps_its_refusal_for_full_and_partial_names() {
    let bus = TestAtspiBus::start().await;
    let _editor = bus.app("Semantic Editor").await;
    let (planes, _) = rig_with(
        SessionKind::Wayland,
        bus.selected.clone(),
        false,
        Environment::new(),
        false,
        |session| pretend_app_identity(session, |_| Err(IdentityRefusal::OperatorAppBlocked)),
    );

    for target in ["Semantic Editor", "Semant", "Editor"] {
        let reply = wire(&planes, "read_state", json!({"target":target})).await;
        assert_eq!(reply["outcome"], "authorization_denied", "{reply}");
        assert_eq!(reply["reason"], "operator_app_blocked", "{reply}");
    }
}

#[test]
fn a_full_name_shared_by_two_running_instances_is_ambiguous() {
    let app = |pid| semantic::Application {
        name: "Semantic Editor".into(),
        pid,
        proof: Ok(VerifiedApp {
            generation: ProcessGeneration {
                pid,
                boot_id: [0; 16],
                start_ticks: 1,
            },
            exe_device: 1,
            exe_inode: 1,
            path: "/usr/bin/semantic-editor".into(),
            subject: "dpkg:semantic-editor".into(),
        }),
        grant: Some(ProcessGrant {
            pid,
            bundle_identity: "dpkg:semantic-editor".into(),
            process_generation_evidence: "fixture".into(),
        }),
    };
    let apps = [app(10), app(11)];

    let names = apps.iter().map(fixture_desktop_names).collect::<Vec<_>>();
    let refusal = select_inventory_app(&apps, &names, "Semantic Editor").unwrap_err();
    assert_eq!(refusal["outcome"], "ambiguous", "{refusal}");
    assert_eq!(refusal["reason"], "ambiguous_app", "{refusal}");
}

fn packaged_proof(pid: u32) -> Result<VerifiedApp, IdentityRefusal> {
    fixture_proof(pid).map(|app| VerifiedApp {
        subject: "dpkg:gnome-clocks".into(),
        ..app
    })
}

/// GNOME's Clocks calls itself "Clocks" and comes in the package
/// "gnome-clocks". An agent that knows the package asked for it in vain while
/// the app stood in front.
#[tokio::test]
async fn an_open_app_is_found_by_the_name_of_its_package() {
    let bus = TestAtspiBus::start().await;
    let _clocks = bus.app("Clocks").await;
    let (planes, _) = rig_with(
        SessionKind::Wayland,
        bus.selected.clone(),
        false,
        Environment::new(),
        false,
        |session| {
            pretend_app_identity(session, packaged_proof);
            pretend_desktop_names(session, None);
        },
    );
    let read = wire_observing_consent(
        &planes,
        "read_state",
        json!({"target":"gnome-clocks"}),
        || {},
    )
    .await;
    assert!(state_text(&read).contains("Message"), "{read}");
    let qualified = wire(&planes, "read_state", json!({"target":"dpkg:gnome-clocks"})).await;
    assert!(state_text(&qualified).contains("Message"), "{qualified}");
    let other = wire(&planes, "read_state", json!({"target":"gnome-clock"})).await;
    assert_eq!(other["outcome"], "no_running_app_named", "{other}");
}

#[tokio::test]
async fn verified_aliases_and_listed_names_read_the_same_app_with_one_permission() {
    let bus = TestAtspiBus::start().await;
    let _peer = bus.app("Clocks Accessibility").await;
    let (planes, _) = rig_with(
        SessionKind::Wayland,
        bus.selected.clone(),
        false,
        Environment::new(),
        false,
        |session| {
            pretend_app_identity(session, packaged_proof);
            pretend_desktop_names(
                session,
                Some(|_| {
                    vec![DesktopName {
                        name: "Clocks".into(),
                        id: "org.gnome.clocks.desktop".into(),
                    }]
                }),
            );
        },
    );
    let read =
        wire_observing_consent(&planes, "read_state", json!({"target":"Clocks"}), || {}).await;
    assert!(state_text(&read).contains("Message"), "{read}");
    for target in [
        "clocks",
        "GNOME-CLOCKS",
        "dpkg:gnome-clocks",
        "org.gnome.clocks.desktop",
    ] {
        let reply = wire(&planes, "read_state", json!({"target":target})).await;
        assert!(state_text(&reply).contains("Message"), "{target}: {reply}");
    }
    let partial = wire(&planes, "read_state", json!({"target":"Clock"})).await;
    assert_eq!(partial["outcome"], "no_running_app_named", "{partial}");
    assert_eq!(
        partial["candidates"],
        json!([{
            "name": "org.gnome.clocks.desktop", "bundle_identity": "org.gnome.clocks.desktop",
            "pid": std::process::id(),
        }]),
        "{partial}"
    );

    let listed = wire(&planes, "list_apps", json!({})).await;
    let rows = listed["apps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["running"] == true)
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 1, "{listed}");
    assert_eq!(rows[0]["name"], "Clocks Accessibility", "{listed}");
    let session = linux_session_for(planes.computer.as_ref().unwrap()).unwrap();
    for row in rows {
        let name = row["name"].as_str().unwrap();
        let (grant, _) = select_app(session, name, false).await.unwrap();
        assert_eq!(
            row["bundle_identity"].as_str(),
            Some(grant.bundle_identity.as_str())
        );
        assert_eq!(row["pid"].as_u64(), Some(u64::from(grant.pid)));
        let read = wire(&planes, "read_state", json!({"target":name})).await;
        assert_eq!(read["outcome"], "completed", "{name}: {read}");
    }
}

fn proved_running_fixture(pid: u32, name: &str, subject: &str) -> semantic::Application {
    semantic::Application {
        name: name.into(),
        pid,
        proof: Ok(VerifiedApp {
            generation: ProcessGeneration {
                pid,
                boot_id: [0; 16],
                start_ticks: 1,
            },
            exe_device: 1,
            exe_inode: pid.into(),
            path: format!("/usr/bin/test-program-{pid}").into(),
            subject: subject.into(),
        }),
        grant: Some(ProcessGrant {
            pid,
            bundle_identity: subject.into(),
            process_generation_evidence: "fixture".into(),
        }),
    }
}

#[tokio::test]
async fn ambiguous_running_names_return_complete_candidates_on_the_wire() {
    let bus = TestAtspiBus::start().await;
    let (planes, _) = rig_with(
        SessionKind::Wayland,
        bus.selected.clone(),
        false,
        Environment::new(),
        false,
        |session| {
            pretend_desktop_inventory(session, || {
                vec![
                    proved_running_fixture(10, "Shared", "dpkg:first"),
                    proved_running_fixture(11, "Shared", "dpkg:second"),
                ]
            });
            pretend_desktop_names(
                session,
                Some(|app| {
                    if app.pid == 10 {
                        vec![DesktopName {
                            id: "org.example.First.desktop".into(),
                            name: "First Editor".into(),
                        }]
                    } else {
                        vec![]
                    }
                }),
            );
        },
    );
    let reply = wire(&planes, "read_state", json!({"target":"Shared"})).await;
    assert_eq!(reply["outcome"], "ambiguous_app", "{reply}");
    assert_eq!(
        reply["candidates"],
        json!([
            {"name":"First Editor", "bundle_identity":"org.example.First.desktop", "pid":10},
            {"name":"test-program-11", "bundle_identity":"dpkg:second", "pid":11},
        ]),
        "{reply}"
    );
    // The second one has no ID that would select it.
    let remedy = reply["remedy"].as_str().unwrap();
    assert!(
        remedy.contains("ask the person to close the other app"),
        "{reply}"
    );
}

#[test]
fn verified_clocks_wins_over_a_program_registering_its_name() {
    let impostor = proved_running_fixture(11, "Clocks", "dpkg:other-app");
    let real = proved_running_fixture(10, "Clocks Accessibility", "dpkg:gnome-clocks");
    let apps = [impostor, real];
    let names = [
        vec![],
        vec![DesktopName {
            id: "org.gnome.clocks.desktop".into(),
            name: "Clocks".into(),
        }],
    ];
    let (_, grant) = select_inventory_app(&apps, &names, "Clocks")
        .unwrap()
        .unwrap();
    assert_eq!(grant.bundle_identity, "dpkg:gnome-clocks");
    assert_eq!(grant.pid, 10);

    let (_, grant) = select_inventory_app(&apps[..1], &names[..1], "Clocks")
        .unwrap()
        .unwrap();
    assert_eq!(grant.bundle_identity, "dpkg:other-app");
    assert_eq!(grant.pid, 11);

    let mut unproved = proved_running_fixture(12, "Clocks", "dpkg:unproved");
    unproved.proof = Err(IdentityRefusal::AppIdentityUnproven);
    unproved.grant = None;
    let refusal = select_inventory_app(&[unproved], &[vec![]], "Clocks").unwrap_err();
    assert_eq!(refusal["reason"], "app_identity_unproven", "{refusal}");
}

#[test]
fn different_running_programs_suggest_desktop_ids_not_their_shared_package_or_name() {
    let app = |pid, subject| proved_running_fixture(pid, "Registered Name", subject);
    let names = [
        vec![DesktopName {
            id: "test-first.desktop".into(),
            name: "Shared Name".into(),
        }],
        vec![DesktopName {
            id: "test-second.desktop".into(),
            name: "Shared Name".into(),
        }],
    ];
    for (second, target) in [
        ("dpkg:test-pkg", "TEST-PKG"),
        ("dpkg:test-other", "Shared Name"),
        ("dpkg:test-other", "Registered Name"),
    ] {
        let apps = [app(10, "dpkg:test-pkg"), app(11, second)];
        let refusal = select_inventory_app(&apps, &names, target).unwrap_err();
        assert_eq!(refusal["outcome"], "ambiguous_app", "{refusal}");
        for (index, candidate) in refusal["candidates"].as_array().unwrap().iter().enumerate() {
            let id = candidate["bundle_identity"].as_str().unwrap();
            let (_, grant) = select_inventory_app(&apps, &names, id).unwrap().unwrap();
            assert_eq!(grant.pid, apps[index].pid);
        }
    }
    let apps = [app(10, "snap:test-pkg"), app(11, "snap:test-other")];
    assert_eq!(
        select_inventory_app(&apps, &[vec![], vec![]], "snap:test-pkg")
            .unwrap()
            .unwrap()
            .1
            .pid,
        10
    );
}
