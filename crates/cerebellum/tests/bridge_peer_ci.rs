// Separate test binary: re-executes itself with fenced homes for the embedded daemon.
#![cfg(all(feature = "bridge-test-identities", any(target_os = "linux", windows)))]

#[path = "bridge_peer_ci/discarded_tabs.rs"]
mod discarded_tabs;
#[path = "bridge_peer_ci/foreign_frame.rs"]
mod foreign_frame;
#[path = "support/managed_settings.rs"]
mod managed_settings;
#[path = "bridge_peer_ci/navigation_guard.rs"]
mod navigation_guard;
#[cfg(target_os = "linux")]
#[path = "bridge_peer_ci/shown_words.rs"]
mod shown_words;
mod support;
#[path = "bridge_peer_ci/tab_return.rs"]
mod tab_return;

use serde_json::json;
use std::path::{Path, PathBuf};
use std::{fs, time::Duration};

const RUN_LIMIT: Duration = Duration::from_secs(120);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires the real-browser job's signed listener and installed extension"]
async fn signed_listener_round_trips_with_real_extension() {
    use cerebellum::user_browser_bridge::{BridgeListener, Route, Terminal};

    // The program closes its process before it listens (`main`), so this session
    // does, too. A hosted runner's administrator can open closed processes, so a
    // missing right doesn't fail here: `windows_closed_program.rs` checks that.
    #[cfg(windows)]
    {
        subc_os::windows_acl::restrict_current_process().unwrap();
        cerebellum_windows::leave_image_query_to_the_person().unwrap();
    }
    let coord = PathBuf::from(std::env::var_os("CK_BRIDGE_CI_COORD").unwrap());
    #[cfg(target_os = "linux")]
    let planes = shown_words::planes();
    #[cfg(target_os = "linux")]
    let bridge = planes.user_browser.clone();
    #[cfg(windows)]
    let bridge = cerebellum::user_browser_bridge::UserBrowserBridge::new();
    let _listener = BridgeListener::bind(bridge.clone()).expect("bind the real bridge listener");
    fs::write(coord.join("listener-ready"), []).unwrap();
    let epoch = tokio::time::timeout(Duration::from_secs(40), async {
        loop {
            if let Some(epoch) = bridge.connected_epoch() {
                break epoch;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the real Chrome native host did not reach admission");
    #[cfg(target_os = "linux")]
    assert_peer_sources(&coord);
    let outcome = bridge
        .invoke(
            Route {
                channel: 1,
                epoch: 1,
            },
            json!({"version": 2, "action": "status"}),
            cerebellum::CancelHandle::pending(),
        )
        .await;
    assert_eq!(outcome.terminal, Terminal::Completed, "{outcome:?}");
    assert_eq!(outcome.epoch, epoch);
    assert_eq!(outcome.input_dispatched, Some(false));
    let result = outcome.result.expect("the extension's status reply");
    assert_eq!(result["connection_epoch"], epoch);
    assert_eq!(result["tabs"], json!([]));
    assert!(result["extension_revision"].as_u64().is_some_and(|n| n > 0));
    // A successful status request with this epoch proves the extension consumed
    // host_accepted; it ignores attach and dispatch frames until then.
    println!("host_accepted epoch={epoch}; extension status round trip completed");
    if let Ok(url) = std::env::var("CK_BRIDGE_CI_TAB_RETURN_URL") {
        tab_return::returns_one_handed_tab(&bridge, &coord, &url, epoch).await;
        return;
    }
    if let Ok(url) = std::env::var("CK_BRIDGE_CI_DISCARD_URL") {
        discarded_tabs::keep_their_handles_and_claims(&bridge, &coord, &url, epoch).await;
        return;
    }
    if let Ok(url) = std::env::var("CK_BRIDGE_CI_FOREIGN_FRAME_URL") {
        foreign_frame::is_left_by_a_navigation_only(&bridge, &coord, &url, epoch).await;
        return;
    }
    // The guard fixture leaves rules armed after its delayed popup click. Run
    // the unguarded downloads first: both servers use the same initiator host.
    #[cfg(target_os = "linux")]
    if let Ok(url) = std::env::var("CK_BRIDGE_CI_DOWNLOAD_URL") {
        let mut failed = Vec::new();
        for case in ["background", "active"] {
            let (bridge, coord, url) = (bridge.clone(), coord.clone(), format!("{url}{case}"));
            // The active control must run even when the background assertion fails.
            if tokio::spawn(
                async move { exercise_click_download(&bridge, &url, &coord, case).await },
            )
            .await
            .is_err()
            {
                failed.push(case);
            }
        }
        assert!(
            failed.is_empty(),
            "download fixture cases failed: {failed:?}"
        );
        exercise_present(&bridge, &coord, &format!("{url}present")).await;
    }
    if let Ok(url) = std::env::var("CK_BRIDGE_CI_NAVIGATION_URL") {
        navigation_guard::blocks_unapproved_document_requests(&bridge, &url, &coord).await;
        #[cfg(target_os = "linux")]
        shown_words::real_chrome_user_click_binds_the_words_that_were_read(&planes, &url, &coord)
            .await;
    }
}

/// The session tells which way both sides have to find each other's process. By the
/// first admission, both have written it into their checkpoint files.
#[cfg(target_os = "linux")]
fn assert_peer_sources(coord: &Path) {
    use cerebellum_bridge_protocol::test_identities::{PEER_FROM_PIDFD, PEER_FROM_PROCESS_ID};
    let expected = match std::env::var("CK_BRIDGE_CI_PEER_SOURCE").as_deref() {
        Ok("pidfd") => PEER_FROM_PIDFD,
        Ok("process-id") => PEER_FROM_PROCESS_ID,
        other => panic!("the session must name the expected way, got {other:?}"),
    };
    for side in ["host-step", "server-step"] {
        let checkpoint = fs::read_to_string(coord.join(side)).unwrap();
        assert_eq!(
            checkpoint.lines().nth(1),
            Some(expected),
            "{side}: {checkpoint:?}"
        );
        println!("{side}: {expected}");
    }
}

#[cfg(target_os = "linux")]
async fn exercise_present(
    bridge: &cerebellum::user_browser_bridge::UserBrowserBridge,
    coord: &Path,
    url: &str,
) {
    use cerebellum::user_browser_bridge::{Route, Terminal};
    let route = Route {
        channel: 1,
        epoch: 1,
    };
    let invoke = |command| async move {
        bridge
            .invoke(route, command, cerebellum::CancelHandle::pending())
            .await
    };
    let opened = invoke(json!({"version":2,"action":"open_tab","url":url})).await;
    assert_eq!(opened.terminal, Terminal::Completed, "{opened:?}");
    let tab = opened.result.unwrap()["tab"].clone();
    fs::write(coord.join("present-ready"), []).unwrap();
    tokio::time::timeout(Duration::from_secs(8), async {
        while !coord.join("present-go").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the launcher did not arm observation for the background tab");
    let presented = invoke(json!({"version":2,"action":"present","tab":tab})).await;
    assert_eq!(presented.terminal, Terminal::Completed, "{presented:?}");
    assert_eq!(presented.input_dispatched, Some(true));
    assert_eq!(presented.result.unwrap()["tab"], tab);
    fs::write(coord.join("present-ended"), []).unwrap();
}

#[cfg(target_os = "linux")]
async fn exercise_click_download(
    bridge: &cerebellum::user_browser_bridge::UserBrowserBridge,
    url: &str,
    coord: &Path,
    case: &str,
) {
    use cerebellum::user_browser_bridge::{Route, Terminal};
    use serde_json::Value;

    let invoke = |command: Value| async move {
        bridge
            .invoke(
                Route {
                    channel: 1,
                    epoch: 1,
                },
                command,
                cerebellum::CancelHandle::pending(),
            )
            .await
    };
    let opened = invoke(json!({"version":2,"action":"open_tab"})).await;
    assert_eq!(opened.terminal, Terminal::Completed, "{opened:?}");
    let tab = opened.result.unwrap()["tab"].clone();
    let navigate = invoke(json!({"version":2,"action":"cdp","tab":tab,"commands":[{"method":"Page.navigate","params":{"url":url}}]})).await;
    assert_eq!(navigate.terminal, Terminal::Completed, "{navigate:?}");
    let (read, link) = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let read = invoke(json!({"version":2,"action":"cdp","tab":tab,"commands":[
                {"method":"Accessibility.enable","params":{}},
                {"method":"Accessibility.getFullAXTree","params":{}}
            ]}))
            .await;
            if let Some(result) = read
                .result
                .filter(|result| result["observer_available"] == true)
            {
                let link = result["results"][1]["result"]["nodes"]
                    .as_array()
                    .and_then(|nodes| {
                        nodes.iter().find(|node| {
                            node["role"]["value"] == "link"
                                && node["name"]["value"] == "Download fixture attachment"
                        })
                    })
                    .and_then(|node| node["backendDOMNodeId"].as_u64());
                if let Some(link) = link {
                    break (result, link);
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the loopback attachment page did not become readable");
    fs::write(coord.join(format!("trace-{case}-ready")), []).unwrap();
    // The launcher gives the active fixture two bounded first-paint waits,
    // with a window resize between them if Chrome did not draw on its own.
    let arm_timeout = Duration::from_secs(if case == "active" { 30 } else { 8 });
    tokio::time::timeout(arm_timeout, async {
        while !coord.join(format!("trace-{case}-go")).exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the launcher did not arm input tracing for the owned tab");
    let prepared = invoke(json!({"version":2,"action":"cdp","tab":tab,"interaction_epoch":read["interaction_epoch"],"observer_continuity":read["observer_continuity"],"commands":[
        {"method":"Emulation.setFocusEmulationEnabled","params":{"enabled":true}}
    ]})).await;
    if unpainted_download_case(&prepared, case, coord) {
        return;
    }
    assert_eq!(prepared.terminal, Terminal::Completed, "{prepared:?}");
    assert_eq!(prepared.input_dispatched, Some(false), "{prepared:?}");
    let measured = invoke(json!({"version":2,"action":"cdp","tab":tab,"commands":[
        {"method":"DOM.enable","params":{}},
        {"method":"DOM.getContentQuads","params":{"backendNodeId":link}},
        {"method":"Page.getLayoutMetrics","params":{}},
        {"method":"Page.getFrameTree","params":{}}
    ]}))
    .await;
    assert_eq!(measured.terminal, Terminal::Completed, "{measured:?}");
    let measured = measured.result.unwrap();
    let quad = measured["results"][1]["result"]["quads"][0]
        .as_array()
        .filter(|quad| quad.len() == 8)
        .unwrap_or_else(|| panic!("the fixture link has no visible quad: {measured}"));
    let midpoint = |axis| {
        quad.iter()
            .skip(axis)
            .step_by(2)
            .map(|p| p.as_f64().unwrap())
            .sum::<f64>()
            / 4.0
    };
    let (x, y) = (midpoint(0), midpoint(1));
    let frame = &measured["results"][3]["result"]["frameTree"]["frame"];
    let hit = invoke(json!({"version":2,"action":"cdp","tab":tab,"commands":[
        {"method":"DOM.getNodeForLocation","params":{"x":x,"y":y,"includeUserAgentShadowDOM":false}}
    ]}))
    .await;
    assert_eq!(hit.terminal, Terminal::Completed, "{hit:?}");
    let hit = hit.result.unwrap();
    let hit_backend = hit["results"][0]["result"]["backendNodeId"].as_u64();
    assert_eq!(hit_backend, Some(link), "{hit}");
    fs::write(coord.join(format!("trace-{case}-geometry")), format!("link backend={link}; quad={quad:?}; click=({x}, {y}); hit backend={hit_backend:?}; CSS viewport={}; device viewport={}", measured["results"][2]["result"]["cssVisualViewport"], measured["results"][2]["result"]["visualViewport"])).unwrap();
    let clicked = invoke(json!({"version":2,"action":"cdp","tab":tab,"interaction_epoch":read["interaction_epoch"],"observer_continuity":read["observer_continuity"],"commands":[
        {"method":"Emulation.setFocusEmulationEnabled","params":{"enabled":true}},
        {"method":"Input.dispatchMouseEvent","frame_id":frame["id"],"loader_id":frame["loaderId"],"session_id":"root","params":{"type":"mousePressed","x":x,"y":y,"button":"left","clickCount":1,"clickTarget":{"backendNodeId":link,"rowAncestors":[]}}},
        {"method":"Input.dispatchMouseEvent","frame_id":frame["id"],"loader_id":frame["loaderId"],"session_id":"root","params":{"type":"mouseReleased","x":x,"y":y,"button":"left","clickCount":1}}
    ]})).await;
    if unpainted_download_case(&clicked, case, coord) {
        return;
    }
    fs::write(coord.join(format!("trace-{case}-ended")), "clicked").unwrap();
    assert_eq!(clicked.terminal, Terminal::Completed, "{clicked:?}");
    assert_eq!(clicked.input_dispatched, Some(true));
    let result = clicked.result.unwrap();
    let observation = result["download_observation"].as_str().unwrap_or("missing");
    let served = coord.join(format!("attachment-response-{case}"));
    tokio::time::timeout(Duration::from_secs(3), async {
        while !served.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap_or_else(|_| panic!("{case} click did not request the fixture attachment; extension observation: {observation}; reply: {result}"));
    match observation {
        "matched_navigation" | "event_only" => {
            let (base, _) = url.rsplit_once('/').unwrap();
            assert_eq!(
                result["download"],
                json!({"url":format!("{base}/attachment/{case}")}),
                "{result}"
            );
        }
        "no_signal" | "not_enabled" => assert!(
            result.get("download").is_none(),
            "download claimed without an event: {result}"
        ),
        _ => panic!("unexpected download observation: {result}"),
    }
    assert_eq!(
        result["interaction_epoch"], read["interaction_epoch"],
        "{result}"
    );
}

#[cfg(target_os = "linux")]
fn unpainted_download_case(
    outcome: &cerebellum::user_browser_bridge::ActionOutcome,
    case: &str,
    coord: &Path,
) -> bool {
    use cerebellum::user_browser_bridge::Terminal;
    let reason = outcome
        .extension_reason
        .as_deref()
        .and_then(|reason| serde_json::from_str::<serde_json::Value>(reason).ok());
    if !reason
        .as_ref()
        .is_some_and(|reason| reason["reason"] == "viewport_not_ready")
    {
        return false;
    }
    // Let the launcher collect the failed active control before this assertion.
    fs::write(coord.join(format!("trace-{case}-ended")), "unpainted").unwrap();
    assert_eq!(
        case, "background",
        "the active control must draw: {outcome:?}"
    );
    assert_eq!(outcome.terminal, Terminal::Refused, "{outcome:?}");
    assert_eq!(outcome.input_dispatched, Some(false), "{outcome:?}");
    assert!(!coord.join(format!("attachment-response-{case}")).exists());
    true
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scratch_subc_serves_the_signed_bridge() {
    // The probe job supplies the rendezvous directory. Feature-enabled unit
    // tests do not start a supervised daemon unless that job is running.
    let Some(coord) = std::env::var_os("CK_BRIDGE_CI_COORD").map(PathBuf::from) else {
        return;
    };
    let Some(home) =
        managed_settings::fenced_home("scratch_subc_serves_the_signed_bridge", RUN_LIMIT).await
    else {
        return;
    };
    let mut module_env = support::fenced_module_env(&home);
    let config =
        cortexkit_test_support::fenced_subc_env_dir(&home, "XDG_CONFIG_HOME").join("cortexkit");
    let data =
        cortexkit_test_support::fenced_subc_env_dir(&home, "XDG_DATA_HOME").join("cortexkit");
    let run = data.join("run");
    fs::create_dir_all(&config).unwrap();
    fs::create_dir_all(&run).unwrap();
    fs::write(config.join("cerebellum.jsonc"), b"{}").unwrap();

    let (override_var, endpoint) = bridge_endpoint(&coord);
    module_env.insert(override_var.into(), PathBuf::from(&endpoint));
    module_env.insert(
        "CK_BRIDGE_TEST_CHECKPOINT".into(),
        coord.join("server-step"),
    );
    module_env.insert(
        cerebellum_bridge_protocol::test_identities::DATA_DIR_ENV.into(),
        coord.join("data"),
    );
    // Start the signed daemon where it is: the host that the tests put beside it
    // accepts it only from there.
    let binary = PathBuf::from(
        std::env::var_os("CK_BRIDGE_CI_SERVER").expect("signed release daemon image"),
    );
    assert_eq!(binary.parent(), Some(coord.join("install").as_path()));
    let daemon_path = home.join("subc.jsonc");
    fs::write(
        &daemon_path,
        serde_json::to_vec(&json!({
            "version": 1,
            "modules": {
                "cerebellum": {"program": binary, "env": module_env, "reserved": true}
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let daemon_config =
        subc_daemon::bootstrap::BootstrapConfig::new(home.join("subc-connection.json"), 0)
            .with_privacy_trampoline(support::privacy_trampoline())
            .with_daemon_config_path(&daemon_path)
            .unwrap()
            .with_capture_logs_dir(run.join("logs"))
            .with_terminal_journal_path(run.join("terminals.jsonl"))
            .with_live_children_record(run.join("live-children.json"))
            .with_machine_id_path(data.join("machine-id"))
            .with_config_store_root(data.join("config-store"))
            .unwrap();
    let mut daemon = tokio::spawn(subc_daemon::bootstrap::run_with_config(daemon_config));
    let launched = tokio::time::timeout(Duration::from_secs(30), async {
        while !listening(&endpoint) && !daemon.is_finished() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if daemon.is_finished() {
            panic!(
                "Subc exited before the signed cerebellum listener: {:?}",
                (&mut daemon).await
            );
        }
    })
    .await;
    assert!(
        launched.is_ok(),
        "signed cerebellum did not bind after Subc startup: {}",
        fs::read_to_string(run.join("logs/cerebellum.stderr.log")).unwrap_or_default()
    );
    fs::write(coord.join("endpoint"), &endpoint).unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        while !coord.join("stop").exists() {
            assert!(
                !daemon.is_finished(),
                "the scratch Subc daemon quit while the bridge tests were running"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the bridge tests must signal teardown");
    daemon.abort();
    let _ = daemon.await;
}

#[cfg(target_os = "linux")]
fn bridge_endpoint(coord: &Path) -> (&'static str, String) {
    let private = coord.join("bridge");
    cerebellum_core::private_fs::create_dir(&private).unwrap();
    (
        "CK_BRIDGE_TEST_SOCKET",
        private.join("bridge.sock").to_str().unwrap().into(),
    )
}

#[cfg(target_os = "linux")]
fn listening(endpoint: &str) -> bool {
    Path::new(endpoint).exists()
}

#[cfg(windows)]
fn bridge_endpoint(coord: &Path) -> (&'static str, String) {
    (
        "CK_BRIDGE_TEST_PIPE",
        format!(r"\\.\pipe\{}", coord.file_name().unwrap().to_str().unwrap()),
    )
}

#[cfg(windows)]
fn listening(endpoint: &str) -> bool {
    cerebellum_windows::wait_named_pipe(std::ffi::OsStr::new(endpoint), std::num::NonZeroU32::MIN)
        .is_ok()
}
