use cerebellum::user_browser_bridge::{Route, Terminal, UserBrowserBridge};
use cerebellum::CancelHandle;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

pub(super) async fn wait_for_marker(coord: &Path, name: &str) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !coord.join(name).exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the browser fixture did not signal {name}"));
}

pub(super) async fn invoke(
    bridge: &UserBrowserBridge,
    route: Route,
    epoch: u64,
    command: Value,
) -> Value {
    let reply = bridge
        .invoke(route, command.clone(), CancelHandle::pending())
        .await;
    assert_eq!(reply.terminal, Terminal::Completed, "{command}: {reply:?}");
    assert_eq!(reply.epoch, epoch, "{command}: {reply:?}");
    assert_eq!(reply.input_dispatched, Some(false), "{command}: {reply:?}");
    let result = reply.result.expect("the extension's completed reply");
    assert_eq!(result["connection_epoch"], epoch, "{command}: {result}");
    result
}

pub(super) fn status_tabs(result: &Value) -> BTreeMap<String, (bool, bool)> {
    let rows = result["tabs"].as_array().expect("status tabs");
    let tabs: BTreeMap<_, _> = rows
        .iter()
        .map(|row| {
            (
                row["tab"].as_str().expect("tab handle").to_owned(),
                (
                    row["claimed"].as_bool().unwrap(),
                    row["handed"].as_bool().unwrap(),
                ),
            )
        })
        .collect();
    assert_eq!(tabs.len(), rows.len(), "duplicate handles: {result}");
    tabs
}

pub(super) fn read_tab(tab: &str) -> Value {
    json!({"version":2,"action":"cdp","tab":tab,"commands":[
        {"method":"Page.getFrameTree","params":{}},
        {"method":"Accessibility.enable","params":{}},
        {"method":"Accessibility.getFullAXTree","params":{}}
    ]})
}

pub(super) fn read_url(reply: &Value) -> &str {
    reply["results"][0]["result"]["frameTree"]["frame"]["url"]
        .as_str()
        .unwrap_or_else(|| panic!("missing fixture frame URL: {reply}"))
}

pub(super) async fn returns_one_handed_tab(
    bridge: &UserBrowserBridge,
    coord: &Path,
    base: &str,
    epoch: u64,
) {
    let route = Route {
        channel: 1,
        epoch: 1,
    };
    let invoke = |command| invoke(bridge, route, epoch, command);
    let status = || invoke(json!({"version":2,"action":"status"}));
    let seed = invoke(json!({"version":2,"action":"open_tab","url":format!("{base}/seed")})).await;
    let seed = seed["tab"]
        .as_str()
        .expect("Agent group seed handle")
        .to_owned();
    fs::write(coord.join("tab-return-seeded"), []).unwrap();
    wait_for_marker(coord, "tab-return-handed").await;

    let mut handed = status_tabs(&status().await);
    assert_eq!(handed.remove(&seed), Some((true, false)));
    assert_eq!(handed.len(), 2, "expected two handed tabs: {handed:?}");
    let mut handles_by_url = BTreeMap::new();
    for (tab, flags) in handed {
        assert_eq!(flags, (false, true), "{tab} was not unclaimed and handed");
        let claim = invoke(json!({"version":2,"action":"claim_tab","tab":tab})).await;
        assert_eq!(claim["tab"], tab);
        let read = invoke(read_tab(&tab)).await;
        // Status hides URLs. Resolve each handle through a real read instead
        // of assuming the rows follow Chrome's strip or handover order.
        assert!(
            handles_by_url
                .insert(read_url(&read).to_owned(), tab)
                .is_none(),
            "duplicate fixture URL: {read}"
        );
    }
    let returned = &handles_by_url[&format!("{base}/return")];
    let sibling_url = format!("{base}/keep");
    let sibling = &handles_by_url[&sibling_url];
    assert_eq!(
        status_tabs(&status().await),
        BTreeMap::from([
            (seed.clone(), (true, false)),
            (returned.clone(), (true, true)),
            (sibling.clone(), (true, true)),
        ])
    );

    let released = invoke(json!({"version":2,"action":"release_tab","tab":returned})).await;
    assert_eq!(released["tab"], returned.as_str());
    assert_eq!(
        status_tabs(&status().await),
        BTreeMap::from([(seed, (true, false)), (sibling.clone(), (true, true))])
    );
    let read = invoke(read_tab(sibling)).await;
    assert_eq!(read_url(&read), sibling_url);
    let nodes = read["results"][2]["result"]["nodes"]
        .as_array()
        .expect("sibling accessibility tree");
    assert!(
        nodes.iter().any(|node| node["role"]["value"] == "heading"
            && node["name"]["value"] == "Handed tab to keep"),
        "sibling heading missing: {read}"
    );
    fs::write(coord.join("tab-return-check"), []).unwrap();
    wait_for_marker(coord, "tab-return-verified").await;
}
