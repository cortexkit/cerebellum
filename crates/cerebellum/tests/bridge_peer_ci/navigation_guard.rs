use cerebellum::user_browser_bridge::{ActionOutcome, Route, Terminal, UserBrowserBridge};
use cerebellum::CancelHandle;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

async fn invoke(bridge: &UserBrowserBridge, command: Value) -> ActionOutcome {
    bridge
        .invoke(
            Route {
                channel: 1,
                epoch: 1,
            },
            command,
            CancelHandle::pending(),
        )
        .await
}

/// A navigation guard that allows `origins` both for loading a page and for
/// the action itself.
pub(super) fn guard_for(origins: Value, ms: u64, quiet_ms: u64) -> Value {
    let level = json!({"origins":origins,"domains":[]});
    json!({
        "load":level,"action":level,"settle":{"ms":ms,"quiet_ms":quiet_ms},
        "fail_closed_on_cancel":true,"guard_popups":true
    })
}

async fn open(bridge: &UserBrowserBridge) -> Value {
    let reply = invoke(bridge, json!({"version":2,"action":"open_tab"})).await;
    assert_eq!(reply.terminal, Terminal::Completed, "{reply:?}");
    reply.result.unwrap()["tab"].clone()
}

fn assert_blocked(
    case: &str,
    reply: ActionOutcome,
    denied_origin: &str,
    input: bool,
    new_popup: bool,
) {
    assert_eq!(reply.terminal, Terminal::Refused, "{case}: {reply:?}");
    assert_eq!(reply.input_dispatched, Some(input), "{case}: {reply:?}");
    let refusal: Value = serde_json::from_str(reply.extension_reason.as_deref().unwrap()).unwrap();
    assert_eq!(refusal["reason"], "navigation_blocked", "{case}: {refusal}");
    // A new popup can be blocked before Chrome places it in the Agent group
    // and the route claims it. Blocks on an already-claimed tab keep the origin.
    if !new_popup || refusal.get("origin").is_some() {
        assert_eq!(refusal["origin"], denied_origin, "{case}: {refusal}");
    }
}

pub(super) async fn blocks_unapproved_document_requests(
    bridge: &UserBrowserBridge,
    base: &str,
    coord: &Path,
) {
    let denied = std::env::var("CK_BRIDGE_CI_NAVIGATION_DENIED").unwrap();
    let child = base.replace("127.0.0.1", "localhost");
    let guard = guard_for(json!([base, child]), 3000, 500);

    let tab = open(bridge).await;
    let hop = invoke(
        bridge,
        json!({
            "version":2,"action":"cdp","tab":tab,"navigation_guard":guard,
            "commands":[{"method":"Page.navigate","params":{"url":format!("{base}/main-redirect")}}]
        }),
    )
    .await;
    assert_blocked("main frame redirect", hop, &denied, false, false);
    leaves_error_page(bridge, &tab, &guard, &format!("{base}/frame-host")).await;

    // Rust handles an explicit _blank link as an openerless background tab,
    // then a guarded Page.navigate. The adapter test checks that routing;
    // this fixture checks the same sequence against a real redirect response.
    let new_tab = open(bridge).await;
    // Load the pinned public-site rules in real Chrome as well. A loopback
    // destination is not covered even when all public sites are approved.
    let mut public_guard = guard.clone();
    public_guard["public_sites"] = json!({
        "rules": include_str!("../../resources/public_suffix_list.dat"),
        "excluded_suffixes": ["localhost", "local", "corp"],
    });
    for level in ["load", "action"] {
        public_guard[level]["public_sites"] = json!(true);
    }
    let hop = invoke(
        bridge,
        json!({
            "version":2,"action":"cdp","tab":new_tab,"navigation_guard":public_guard,
            "commands":[{"method":"Page.navigate","params":{"url":format!("{base}/new-tab-redirect")}}]
        }),
    )
    .await;
    assert_blocked("new tab redirect", hop, &denied, false, false);

    let tab = open(bridge).await;
    // On a busy test computer Chrome sometimes fails to connect to the child's
    // server and shows an error page in the frame. Nothing in it can start the
    // navigation then, so the check below would say nothing about the guard. A
    // child that the guard itself blocks is no such case: the reply names it.
    let mut tries = 0;
    while !coord.join("served-frame-child").exists() {
        tries += 1;
        assert!(tries <= 3, "Chrome never asked the child frame's server");
        let loaded = invoke(
            bridge,
            json!({
                "version":2,"action":"cdp","tab":tab,"navigation_guard":guard,
                "commands":[{"method":"Page.navigate","params":{"url":format!("{base}/frame-trigger")}}]
            }),
        )
        .await;
        assert_eq!(loaded.terminal, Terminal::Completed, "{loaded:?}");
        let loaded = loaded.result.unwrap();
        assert!(loaded.get("embedded_blocked").is_none(), "{loaded}");
    }
    println!("the child frame was served after {tries} page load(s)");
    // A hidden tab can accept DOM.focus without delivering the page's focus
    // event. Present the fixture tab before taking the input baseline.
    let presented = invoke(bridge, json!({"version":2,"action":"present","tab":tab})).await;
    assert_eq!(presented.terminal, Terminal::Completed, "{presented:?}");
    // Focus triggers a script navigation from an existing out-of-process
    // child. No simulated Chrome events or request interception are supplied
    // by the test. The launcher checks both HTTP servers' request markers.
    let (fresh, backend) = read_control(bridge, &tab, "INPUT").await;
    let focus = invoke(bridge, json!({
        "version":2,"action":"cdp","tab":tab,"navigation_guard":guard,
        "interaction_epoch":fresh["interaction_epoch"],"observer_continuity":fresh["observer_continuity"],
        "commands":[{"method":"DOM.enable","params":{}},{"method":"DOM.focus","params":{"backendNodeId":backend}}]
    })).await;
    // Only the frame's own page was stopped, so the action finishes.
    assert_eq!(focus.terminal, Terminal::Completed, "{focus:?}");
    assert_eq!(focus.input_dispatched, Some(true), "{focus:?}");
    let focus = focus.result.unwrap();
    assert_eq!(focus["embedded_blocked"], json!([denied]), "{focus}");
    println!(
        "blocks_unapproved_document_requests passed for main and out-of-process frame redirects"
    );

    tokio::time::timeout(Duration::from_secs(8), async {
        while !coord.join("ready-person").exists() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the person's pre-existing tab did not install its test listener");
    for case in ["direct", "hop", "meta", "script", "earlier", "delayed"] {
        let tab = open(bridge).await;
        let loaded = invoke(
            bridge,
            json!({
                "version":2,"action":"cdp","tab":tab,"navigation_guard":guard,
                "commands":[{"method":"Page.navigate","params":{"url":format!("{base}/popup-page-{case}")}}]
            }),
        )
        .await;
        assert_eq!(loaded.terminal, Terminal::Completed, "{loaded:?}");
        let presented = invoke(bridge, json!({"version":2,"action":"present","tab":tab})).await;
        assert_eq!(presented.terminal, Terminal::Completed, "{presented:?}");
        // A selected tab can still be unpainted. The launcher checks the
        // actual first paint while the extension debugger is detached.
        std::fs::write(coord.join(format!("popup-{case}-presented")), []).unwrap();
        let painted = coord.join(format!("popup-{case}-painted"));
        tokio::time::timeout(Duration::from_secs(15), async {
            while !painted.is_file() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the {case} popup trigger did not draw its first frame"));
        let clicked = click_popup(bridge, &tab, &guard, case != "delayed").await;
        if ["delayed", "earlier"].contains(&case) {
            assert_eq!(clicked.terminal, Terminal::Completed, "{case}: {clicked:?}");
            assert_eq!(clicked.input_dispatched, Some(true), "{case}: {clicked:?}");
        } else {
            assert_blocked(case, clicked, &denied, true, true);
        }
        let opened = coord.join(format!("opened-popup-{case}"));
        if case == "delayed" {
            assert!(
                !opened.exists(),
                "the delayed popup opened before the plan returned"
            );
        }
        wait_marker(&opened).await;
        if case == "earlier" {
            wait_marker(&coord.join("served-popup-earlier")).await;
            // Change the grants so the second click takes a fresh tab inventory
            // and cannot reuse the scope in which the popup was a new tab.
            let mut next = guard.clone();
            next["load"]["domains"] = json!(["unused-fixture-grant.example.net"]);
            let clicked = click_popup(bridge, &tab, &next, true).await;
            assert_blocked(
                "prior popup location assignment",
                clicked,
                &denied,
                true,
                false,
            );
            wait_marker(&coord.join("attempted-popup-earlier")).await;
        }
        if case == "direct" {
            wait_marker(&coord.join("person-during-popup")).await;
        }
    }
    keyboard_defaults(bridge, base, coord).await;
    press_guard_stops_a_row_inserted_after_the_last_look(bridge, base).await;
    young_frame_press(bridge, base, coord).await;
}

/// The block left Chrome's error page in the tab. The extension must name it
/// and still be able to navigate away, although no observer can run there.
async fn leaves_error_page(bridge: &UserBrowserBridge, tab: &Value, guard: &Value, url: &str) {
    let metadata = || {
        invoke(
            bridge,
            json!({"version":2,"action":"cdp","tab":tab,"commands":[
                {"method":"Page.getFrameTree","params":{}}
            ]}),
        )
    };
    let shown = metadata().await;
    assert_eq!(shown.terminal, Terminal::Completed, "{shown:?}");
    assert_eq!(shown.result.unwrap()["error_page"], "blocked");
    let left = invoke(
        bridge,
        json!({
            "version":2,"action":"cdp","tab":tab,"navigation_guard":guard,
            "commands":[{"method":"Page.navigate","params":{"url":url}}]
        }),
    )
    .await;
    assert_eq!(left.terminal, Terminal::Completed, "{left:?}");
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let landed = metadata().await.result.unwrap();
            if landed["observer_available"] == true {
                assert!(landed.get("error_page").is_none(), "{landed}");
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the page after the error page never became observable");
    println!("leaves_error_page passed after a blocked main frame redirect");
}

async fn keyboard_defaults(bridge: &UserBrowserBridge, base: &str, coord: &Path) {
    let tab = open(bridge).await;
    let guard = guard_for(json!([base]), 0, 1);
    let loaded = invoke(
        bridge,
        json!({
            "version":2,"action":"cdp","tab":tab,"navigation_guard":guard,
            "commands":[{"method":"Page.navigate","params":{"url":format!("{base}/key-defaults")}}]
        }),
    )
    .await;
    assert_eq!(loaded.terminal, Terminal::Completed, "{loaded:?}");
    let shown = invoke(bridge, json!({"version":2,"action":"present","tab":tab})).await;
    assert_eq!(shown.terminal, Terminal::Completed, "{shown:?}");
    let (fresh, _) = read_control(bridge, &tab, "INPUT").await;
    let tree = invoke(
        bridge,
        json!({"version":2,"action":"cdp","tab":tab,"commands":[
            {"method":"Page.getFrameTree","params":{}}
        ]}),
    )
    .await
    .result
    .unwrap();
    let frame = &tree["results"][0]["result"]["frameTree"]["frame"];
    let scope = |method, params| {
        json!({"method":method,"params":params,
        "frame_id":frame["id"],"loader_id":frame["loaderId"],"session_id":"root"})
    };
    let act = |commands| {
        invoke(
            bridge,
            json!({"version":2,"action":"cdp","tab":tab,"navigation_guard":guard,
        "interaction_epoch":fresh["interaction_epoch"],"observer_continuity":fresh["observer_continuity"],"commands":commands}),
        )
    };
    let focus_emulation =
        json!({"method":"Emulation.setFocusEmulationEnabled","params":{"enabled":true}});
    let paint = act(vec![focus_emulation.clone()]).await;
    assert_eq!(paint.terminal, Terminal::Completed, "{paint:?}");
    let backend_for = |id| {
        fresh["results"][3]["result"]["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| {
                node["attributes"].as_array().is_some_and(|attributes| {
                    attributes
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .any(|[name, value]| name == "id" && value == id)
                })
            })
            .unwrap()["backendNodeId"]
            .as_u64()
            .unwrap()
    };
    for (id, key, code, virtual_key, text) in [
        ("erase", "Backspace", "Backspace", 8, None),
        ("activate", "Enter", "Enter", 13, Some("\r")),
        ("implicit", "Enter", "Enter", 13, Some("\r")),
        ("space", " ", "Space", 32, Some(" ")),
        ("arrow", "ArrowDown", "ArrowDown", 40, None),
    ] {
        let backend = backend_for(id);
        let identity = json!({"key":key,"code":code,"windowsVirtualKeyCode":virtual_key});
        let mut down = identity.clone();
        down["type"] = json!("keyDown");
        down["focusBackendNodeId"] = json!(backend);
        if let Some(text) = text {
            down["text"] = json!(text);
        }
        let mut up = identity;
        up["type"] = json!("keyUp");
        let reply = act(vec![
            focus_emulation.clone(),
            scope("DOM.enable", json!({})),
            scope("DOM.focus", json!({"backendNodeId":backend})),
            scope("Input.dispatchKeyEvent", down),
            scope("Input.dispatchKeyEvent", up),
        ])
        .await;
        assert_eq!(reply.terminal, Terminal::Completed, "{id}: {reply:?}");
        assert_eq!(reply.input_dispatched, Some(true), "{id}: {reply:?}");
        assert_eq!(
            reply.result.unwrap()["interaction_epoch"],
            fresh["interaction_epoch"],
            "{id}"
        );
        wait_marker(&coord.join(format!("key-default-{id}"))).await;
    }
    let focus_node = |backend| {
        vec![
            focus_emulation.clone(),
            scope("DOM.enable", json!({})),
            scope("DOM.focus", json!({"backendNodeId":backend})),
        ]
    };
    let unicode = backend_for("unicode");
    let mut commands = focus_node(unicode);
    commands.extend("😀中👨‍👩‍👧‍👦🇺🇦👍🏽e\u{301}".chars().map(|scalar| {
        scope(
            "Input.dispatchKeyEvent",
            json!({"type":"char","text":scalar.to_string(),"focusBackendNodeId":unicode}),
        )
    }));
    let reply = act(commands).await;
    assert_eq!(
        reply.terminal,
        Terminal::Completed,
        "Unicode chars: {reply:?}"
    );
    assert_eq!(
        reply.result.unwrap()["interaction_epoch"],
        fresh["interaction_epoch"]
    );
    wait_marker(&coord.join("key-default-unicode")).await;
    let single = backend_for("line-break-single");
    let focused = act(focus_node(single)).await;
    assert_eq!(focused.terminal, Terminal::Completed, "{focused:?}");
    let line_break = act(vec![
        focus_emulation.clone(),
        scope("Input.dispatchKeyEvent", json!({"type":"rawKeyDown","key":"Unidentified","commands":["insertLineBreak"],"focusBackendNodeId":single})),
        scope("Input.dispatchKeyEvent", json!({"type":"keyUp","key":"Unidentified"})),
    ]).await;
    assert_eq!(line_break.terminal, Terminal::Completed, "{line_break:?}");
    assert_eq!(line_break.input_dispatched, Some(false), "{line_break:?}");
    let result = line_break.result.unwrap();
    assert_eq!(result["interaction_epoch"], fresh["interaction_epoch"]);
    assert_eq!(
        result["results"].as_array().unwrap().get(1..),
        Some([json!({"result":{}}), json!({"result":{}})].as_slice())
    );
    let checked = act(focus_node(backend_for("line-break-check"))).await;
    assert_eq!(checked.terminal, Terminal::Completed, "{checked:?}");
    let report = read_report(&coord.join("key-default-line-break")).await;
    assert_eq!(
        report, "keys=0&submissions=0&unchanged=true",
        "unexpected single-line report"
    );
    let mouse = json!({"x":110,"y":200,"button":"left","clickCount":1});
    let mut press = mouse.clone();
    press["type"] = json!("mousePressed");
    // The click service admits the outline, not the covered combobox, as the
    // exact hit. The extension must verify that node without rejecting its listener.
    press["clickTarget"] =
        json!({"backendNodeId":backend_for("dropdown-outline"),"rowAncestors":[]});
    let mut release = mouse;
    release["type"] = json!("mouseReleased");
    let reply = act(vec![
        focus_emulation,
        scope("Input.dispatchMouseEvent", press),
        scope("Input.dispatchMouseEvent", release),
    ])
    .await;
    assert_eq!(
        reply.terminal,
        Terminal::Completed,
        "dropdown outline: {reply:?}"
    );
    assert_eq!(
        reply.input_dispatched,
        Some(true),
        "dropdown outline: {reply:?}"
    );
    wait_marker(&coord.join("dropdown-opened")).await;
    println!("guarded single-line line break sent no keys, left the field unchanged, and submitted nothing");
    println!("keyboard_defaults passed for Backspace, Enter activation and implicit submit, Space toggle, and ArrowDown");
}

async fn press_guard_stops_a_row_inserted_after_the_last_look(
    bridge: &UserBrowserBridge,
    base: &str,
) {
    let tab = open(bridge).await;
    let guard = guard_for(json!([base]), 0, 1);
    let reply = invoke(bridge, json!({"version":2,"action":"cdp","tab":tab,"navigation_guard":guard,
        "commands":[{"method":"Page.navigate","params":{"url":format!("{base}/press-guard-row")}}]})).await;
    assert_eq!(reply.terminal, Terminal::Completed, "{reply:?}");
    let shown = invoke(bridge, json!({"version":2,"action":"present","tab":tab})).await;
    assert_eq!(shown.terminal, Terminal::Completed, "{shown:?}");
    let (_, backend) = read_control(bridge, &tab, "BUTTON").await;
    let tree = invoke(bridge, json!({"version":2,"action":"cdp","tab":tab,"commands":[{"method":"Page.getFrameTree","params":{}}]})).await.result.unwrap();
    let frame = &tree["results"][0]["result"]["frameTree"]["frame"];
    let scope = |method: &str, params: Value| {
        json!({"method":method,"params":params,
        "frame_id":frame["id"],"loader_id":frame["loaderId"],"session_id":"root"})
    };
    let mouse = |kind, y| json!({"type":kind,"x":47,"y":y,"button":"left","clickCount":1});
    // A busy computer can take seconds to draw the new tab, and the extension
    // presses nothing before that. So read and press again until it has.
    let click = async |y, target: Value| {
        let end = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let (reading, _) = read_control(bridge, &tab, "BUTTON").await;
            let mut press = mouse("mousePressed", y);
            press["clickTarget"] = target.clone();
            let reply = invoke(
                bridge,
                json!({"version":2,"action":"cdp","tab":tab,"navigation_guard":guard,
                "interaction_epoch":reading["interaction_epoch"],"observer_continuity":reading["observer_continuity"],"commands":[
                    scope("Emulation.setFocusEmulationEnabled", json!({"enabled":true})),
                    scope("Input.dispatchMouseEvent", press),
                    scope("Input.dispatchMouseEvent", mouse("mouseReleased", y)),
                ]}),
            )
            .await;
            let undrawn = reply
                .extension_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("\"viewport_not_ready\""));
            if !undrawn || tokio::time::Instant::now() >= end {
                return reply;
            }
        }
    };
    let open_button =
        json!({"backendNodeId":backend,"approvedBackendNodeId":backend,"rowAncestors":[]});
    let stopped = click(23, open_button.clone()).await;
    assert_eq!(stopped.terminal, Terminal::Refused, "{stopped:?}");
    assert_eq!(stopped.input_dispatched, Some(false), "{stopped:?}");
    let refusal: Value =
        serde_json::from_str(stopped.extension_reason.as_deref().unwrap()).unwrap();
    assert_eq!(refusal["reason"], "target_moved", "{refusal}");

    let second = click(63, open_button).await;
    assert_eq!(second.terminal, Terminal::Completed, "{second:?}");
    let (after, _) = read_control(bridge, &tab, "BUTTON").await;
    let nodes = after["results"][3]["result"]["nodes"].as_array().unwrap();
    let attributes = |id| {
        nodes
            .iter()
            .filter_map(|node| node["attributes"].as_array())
            .find(|attrs| {
                attrs
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .any(|pair| pair[0] == "id" && pair[1] == id)
            })
            .unwrap()
    };
    assert!(!attributes("delete").contains(&json!("data-wrong")));
    assert!(attributes("open").contains(&json!("data-clicked")));

    // For text that a web component shows, the hit is the slot in its button.
    let read = invoke(bridge, json!({"version":2,"action":"cdp","tab":tab,"commands":[
        {"method":"DOM.enable","params":{}},
        {"method":"DOM.getNodeForLocation","params":{"x":47,"y":108,"includeUserAgentShadowDOM":false}},
        {"method":"DOM.getFlattenedDocument","params":{"depth":-1,"pierce":true}}
    ]}))
    .await;
    let read = read.result.unwrap();
    let nodes = read["results"][2]["result"]["nodes"].as_array().unwrap();
    let node = |key: &str, value: &Value| nodes.iter().find(|node| node[key] == *value).unwrap();
    let slot = node("nodeName", &json!("SLOT"));
    assert_eq!(
        read["results"][1]["result"]["backendNodeId"], slot["backendNodeId"],
        "{read}"
    );
    let button = &node("nodeId", &slot["parentId"])["backendNodeId"];
    let shown = click(
        108,
        json!({"backendNodeId":slot["backendNodeId"],"approvedBackendNodeId":button,"rowAncestors":[]}),
    )
    .await;
    assert_eq!(shown.terminal, Terminal::Completed, "{shown:?}");
    let (after, _) = read_control(bridge, &tab, "BUTTON").await;
    assert!(after["results"][3]["result"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|node| node["nodeName"] == "X-BUTTON"
            && node["attributes"]
                .as_array()
                .unwrap()
                .contains(&json!("data-clicked"))));
}

async fn young_frame_press(bridge: &UserBrowserBridge, base: &str, coord: &Path) {
    let tab = open(bridge).await;
    let guard = guard_for(json!([base]), 0, 1);
    let reply = invoke(
        bridge,
        json!({"version":2,"action":"cdp","tab":tab,"navigation_guard":guard,
        "commands":[{"method":"Page.navigate","params":{"url":format!("{base}/young-press")}}]}),
    )
    .await;
    assert_eq!(reply.terminal, Terminal::Completed, "{reply:?}");
    let shown = invoke(bridge, json!({"version":2,"action":"present","tab":tab})).await;
    assert_eq!(shown.terminal, Terminal::Completed, "{shown:?}");
    let (fresh, _) = read_control(bridge, &tab, "BUTTON").await;
    let action = |commands| {
        invoke(
            bridge,
            json!({"version":2,"action":"cdp","tab":tab,"navigation_guard":guard,
        "interaction_epoch":fresh["interaction_epoch"],"observer_continuity":fresh["observer_continuity"],"commands":commands}),
        )
    };
    let paint = action(vec![
        json!({"method":"Emulation.setFocusEmulationEnabled","params":{"enabled":true}}),
    ])
    .await;
    assert_eq!(paint.terminal, Terminal::Completed, "{paint:?}");
    let click = action(
        ["mousePressed", "mouseReleased"]
            .into_iter()
            .map(|kind| {
                json!({"method":"Input.dispatchMouseEvent",
        "params":{"type":kind,"x":40,"y":35,"button":"left","clickCount":1}})
            })
            .collect(),
    )
    .await;
    assert_eq!(
        click.terminal,
        Terminal::Completed,
        "young frame press: {click:?}"
    );
    assert_eq!(
        click.result.unwrap()["interaction_epoch"],
        fresh["interaction_epoch"]
    );
    let marker = coord.join("young-pressed");
    wait_marker(&marker).await;
    let age = std::fs::read_to_string(marker)
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!(
        (1200..=3000).contains(&age),
        "young fixture was {age} ms old at press"
    );
    println!("young_frame_press passed with a {age} ms old document");
}

async fn wait_marker(marker: &Path) {
    tokio::time::timeout(Duration::from_secs(4), async {
        while !marker.is_file() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the fixture did not record {}", marker.display()));
}

async fn read_report(path: &Path) -> String {
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            match std::fs::read_to_string(path) {
                Ok(report) => return report,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => panic!("could not read fixture report {}: {error}", path.display()),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the fixture did not deliver {}", path.display()))
}

async fn click_popup(
    bridge: &UserBrowserBridge,
    tab: &Value,
    guard: &Value,
    wait: bool,
) -> ActionOutcome {
    let (fresh, _) = read_control(bridge, tab, "BUTTON").await;
    let mut commands = vec![
        json!({"method":"Input.dispatchMouseEvent","params":{"type":"mousePressed","x":40,"y":40,"button":"left","clickCount":1}}),
        json!({"method":"Input.dispatchMouseEvent","params":{"type":"mouseReleased","x":40,"y":40,"button":"left","clickCount":1}}),
    ];
    if wait {
        commands.push(json!({"method":"Extension.wait","params":{"ms":2000}}));
    }
    invoke(bridge, json!({
        "version":2,"action":"cdp","tab":tab,"navigation_guard":guard,
        "interaction_epoch":fresh["interaction_epoch"],"observer_continuity":fresh["observer_continuity"],
        "commands":commands
    })).await
}

async fn read_control(bridge: &UserBrowserBridge, tab: &Value, node_name: &str) -> (Value, u64) {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let read = invoke(
                bridge,
                json!({"version":2,"action":"cdp","tab":tab,"commands":[
                    {"method":"Accessibility.enable","params":{}},
                    {"method":"Accessibility.getFullAXTree","params":{}},
                    {"method":"DOM.enable","params":{}},
                    {"method":"DOM.getFlattenedDocument","params":{"depth":-1,"pierce":false}}
                ]}),
            )
            .await;
            if let Some(result) = read
                .result
                .filter(|result| result["observer_available"] == true)
            {
                if let Some(backend) = result["results"][3]["result"]["nodes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|node| node["nodeName"] == node_name)
                    .and_then(|node| node["backendNodeId"].as_u64())
                {
                    break (result, backend);
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the fixture control never became readable")
}
