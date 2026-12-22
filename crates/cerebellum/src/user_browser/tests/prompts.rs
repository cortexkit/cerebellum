use super::*;

const SITE: &str = "https://example.com";
const REMEDY: &str = "This page needs the person to sign in or confirm. Tell them, and use present to bring the tab to them; don't fill it in or navigate away.";
const HINT: &str = "Chrome or the system may be asking the person to confirm (for example a passkey or Touch ID). Tell them and wait; use present to bring the tab to them.";

pub(super) fn no_prompt_dom() -> Value {
    let mut document = dom(false, false, false, false);
    document["nodes"][4]["attributes"] = json!(["type", "text"]);
    document
}

fn page(fixture: &Fixture, button: &str, field: &[&str], visible: bool) {
    let mut tree = ax();
    tree["nodes"][1]["name"]["value"] = json!(button);
    tree["nodes"][3]["ignored"] = json!(!visible);
    tree["nodes"][0]["childIds"] = json!(["button", "text", "secret"]);
    tree["nodes"].as_array_mut().unwrap().pop();
    let mut document = dom(false, false, false, false);
    document["nodes"][4]["attributes"] = json!(field);
    let mut state = fixture.state.lock().unwrap();
    state.top_level_only = true;
    state.settled = true;
    state.ax_override = Some(tree);
    state.dom_override = Some(document);
}

async fn call(f: &Fixture, tab: &str, action: &str) -> Value {
    f.call(
        1,
        json!({"browser":"user", "action":action, "tab":tab}),
        "allow_30m",
    )
    .await
    .0
}

#[tokio::test]
async fn reads_report_visible_top_document_credential_prompts() {
    let f = Fixture::new();
    let tab = f.claim(1).await;
    for (field, visible, kind) in [
        (&["type", "password"][..], false, None),
        (&["type", "password"][..], true, Some("sign_in")),
        (
            &["autocomplete", "one-time-code"][..],
            true,
            Some("sign_in"),
        ),
        (
            &["autocomplete", "username webauthn"][..],
            true,
            Some("sign_in"),
        ),
    ] {
        page(&f, "Go", field, visible);
        for action in ["snapshot", "screenshot"] {
            let reply = call(&f, &tab, action).await;
            assert_eq!(reply["outcome"], "ok", "{reply}");
            if let Some(kind) = kind {
                assert_eq!(
                    reply["needs_person"],
                    json!({"kind":kind,"site":SITE}),
                    "{reply}"
                );
                assert_eq!(reply["remedy"], REMEDY);
            } else {
                assert!(reply.get("needs_person").is_none(), "{reply}");
            }
        }
    }
    page(&f, "Sign out", &["type", "text"], true);
    let _ = call(&f, &tab, "snapshot").await;
    page(&f, "Continue", &["type", "password"], true);
    let reply = call(&f, &tab, "snapshot").await;
    assert_eq!(
        reply["needs_person"],
        json!({"kind":"confirm","site":SITE}),
        "{reply}"
    );
}

#[tokio::test]
async fn revision_thirteen_refuses_present_before_dispatch() {
    let f = Fixture::new();
    let tab = f.claim(1).await;
    f.state.lock().unwrap().extension_revision = Some(Some(13));

    let reply = call(&f, &tab, "present").await;
    assert_eq!(reply["reason"], "extension_outdated", "{reply}");
    assert_eq!(reply["detail"]["extension_revision"], 13, "{reply}");
    assert_eq!(reply["detail"]["required_revision"], 14, "{reply}");
    assert_eq!(reply["input_dispatched"], false, "{reply}");
    assert!(
        reply["remedy"].as_str().unwrap().contains("reload"),
        "{reply}"
    );
    assert!(sent(&f, "present").is_empty());
    assert_eq!(sent(&f, "status").len(), 1);
}

#[tokio::test]
async fn explicit_handoff_blocks_only_actions_until_resumed_or_the_prompt_clears() {
    let f = Fixture::new();
    let tab = f.claim(1).await;
    page(&f, "Go", &["type", "password"], true);
    let _ = call(&f, &tab, "snapshot").await;
    let present = call(&f, &tab, "present").await;
    assert_eq!(present["outcome"], "presented", "{present}");
    assert_eq!(present["expires_in_ms"], 600_000);
    assert_eq!(call(&f, &tab, "present").await["outcome"], "handoff_open");
    let read = call(&f, &tab, "snapshot").await;
    assert_eq!(read["needs_person"]["kind"], "sign_in", "{read}");
    let scroll = json!({"browser":"user","action":"scroll","tab":tab,"direction":"down"});
    let held = f.call(1, scroll.clone(), "allow_30m").await.0;
    assert_eq!(held["reason"], "human_in_control", "{held}");
    assert_eq!(held["needs_person"]["kind"], "sign_in", "{held}");
    assert_eq!(held["input_dispatched"], false);
    assert!(!f.state.lock().unwrap().scrolled);
    let resumed = call(&f, &tab, "resume").await;
    assert_eq!(resumed["outcome"], "resumed", "{resumed}");
    assert_eq!(resumed["handoff"], "closed_by_caller");
    assert_eq!(call(&f, &tab, "present").await["outcome"], "presented");
    page(&f, "Go", &["type", "text"], true);
    let scrolled = f.call(1, scroll, "allow_30m").await.0;
    assert_eq!(scrolled["outcome"], "ok", "{scrolled}");
    assert_eq!(call(&f, &tab, "resume").await["outcome"], "no_handoff");
    assert_eq!(
        f.state
            .lock()
            .unwrap()
            .commands
            .iter()
            .filter(|command| command["action"] == "present")
            .count(),
        2
    );
}

#[tokio::test]
async fn navigation_waiting_for_consent_cannot_dispatch_after_present() {
    let (called, entered) = tokio::sync::oneshot::channel();
    let (release, reply) = tokio::sync::oneshot::channel();
    let script = ScriptedCingulate::new()
        .accept_execution_reports()
        .advertise_answer_uptime();
    script
        .then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id":"el_nav"})),
        )
        .then(wire::CONSENT_AWAIT, Reply::Controlled { called, reply });
    let f = Fixture::scripted(&script);
    let tab = f.claim(1).await;
    let pending = f.start(
        1,
        json!({"browser":"user","action":"navigate","tab":tab,"url":"https://example.net/",
               "intent":"read","severity":{"tier":1,"credential":false,"financial":false}}),
        "allow_30m",
    );
    tokio::time::timeout(HANG_GUARD, entered)
        .await
        .expect("navigation waited for a site answer")
        .unwrap();
    // The conversation queue serializes the public tool calls. Exercise the
    // adapter with a handoff that can run independently of that queue.
    let corr = f.corr.fetch_add(1, Ordering::Relaxed);
    let _registration = f.planes.cancellations.register((1, 1, corr));
    let (writer, mut replies) = mpsc::channel(16);
    crate::handle_route_request(
        tool_frame(
            1,
            corr,
            json!({"browser":"user","action":"present","tab":tab}),
        ),
        &writer,
        &f.planes,
    )
    .await
    .unwrap();
    let presented: Value = serde_json::from_slice(&replies.recv().await.unwrap().body).unwrap();
    assert_eq!(presented["outcome"], "presented", "{presented}");
    let store = f.planes.management.agent_grants();
    let answered_at = store.now_ms();
    release
        .send(super::website_reader::answer_accepted(
            store,
            "el_nav",
            "allow_30m",
            Some(answered_at),
        ))
        .unwrap();
    let reply = f.finish(pending).await;
    assert_eq!(reply["reason"], "human_in_control", "{reply}");
    assert_eq!(reply["input_dispatched"], false, "{reply}");
    assert!(sent(&f, "cdp").iter().all(|plan| plan["commands"]
        .as_array()
        .unwrap()
        .iter()
        .all(|step| step["method"] != "Page.navigate")));
    let journal = f.planes.browser.journal_export_for_test().await;
    let actions: Vec<_> = journal
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|entry| entry["detail"]["outcome"] == "dispatch_committed")
        .map(|entry| entry["detail"]["action"].clone())
        .collect();
    assert!(actions.contains(&json!("present")), "{actions:?}");
    assert!(!actions.contains(&json!("navigate")), "{actions:?}");
}

#[tokio::test]
async fn reads_end_a_handoff_when_the_prompt_disappears_and_time_ends_it_even_if_the_prompt_stays()
{
    let f = Fixture::new();
    let tab = f.claim(1).await;
    page(&f, "Go", &["type", "password"], true);
    assert_eq!(
        call(&f, &tab, "snapshot").await["needs_person"]["kind"],
        "sign_in"
    );
    assert_eq!(call(&f, &tab, "present").await["outcome"], "presented");
    page(&f, "Go", &["type", "text"], true);
    assert!(call(&f, &tab, "snapshot")
        .await
        .get("needs_person")
        .is_none());
    assert_eq!(call(&f, &tab, "resume").await["outcome"], "no_handoff");

    page(&f, "Go", &["type", "password"], true);
    assert_eq!(
        call(&f, &tab, "snapshot").await["needs_person"]["kind"],
        "sign_in"
    );
    assert_eq!(call(&f, &tab, "present").await["outcome"], "presented");
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(600)).await;
    tokio::time::resume();
    let scroll = f.call(1, page_scroll(&tab, "down"), "allow_30m").await.0;
    assert_eq!(scroll["outcome"], "ok", "{scroll}");
    assert_eq!(scroll["needs_person"]["kind"], "sign_in", "{scroll}");
}

#[tokio::test]
async fn a_visible_credential_form_is_reported_without_a_visible_password_field() {
    let f = Fixture::new();
    let tab = f.claim(1).await;
    page(&f, "Continue", &["type", "password"], false);
    {
        let mut state = f.state.lock().unwrap();
        state.dom_override.as_mut().unwrap()["nodes"][4]["parentId"] = json!(7);
        state.submit_button = true;
    }
    let reply = call(&f, &tab, "snapshot").await;
    assert_eq!(
        reply["needs_person"],
        json!({"kind":"sign_in","site":SITE}),
        "{reply}"
    );
}

#[tokio::test]
async fn only_an_unchanged_sign_in_click_gets_the_system_prompt_hint() {
    let f = Fixture::new();
    let tab = f.claim(1).await;
    for (label, landing, hint) in [
        ("Go", None, false),
        ("Continue with a passkey", None, true),
        ("Sign in", Some("https://example.com/next"), false),
    ] {
        page(&f, label, &["type", "text"], true);
        f.state.lock().unwrap().click_landing = landing.map(str::to_owned);
        let read = call(&f, &tab, "snapshot").await;
        let reply = f.call(1, json!({
            "browser":"user", "action":"click", "tab":tab,
            "ref":reference(&read, label), "snapshot_id":read["snapshot_id"],
            "intent":"click fixture control", "severity":{"tier":2,"credential":false,"financial":false}
        }), "allow_30m").await.0;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        if hint {
            assert_eq!(
                reply["state_text"].as_str().unwrap().lines().next(),
                Some("Sent; no change on the page yet. Don't repeat the action; read the page again."),
                "{reply}"
            );
        }
        assert_eq!(
            reply["state_text"].as_str().unwrap().contains(HINT),
            hint,
            "{reply}"
        );
    }
}

/// While the person holds a presented tab, a refused action still checks the
/// page for a sign-in prompt. "All public sites" must not let it read a page
/// at a private or unknown address.
#[tokio::test]
async fn a_presented_page_is_checked_for_a_prompt_only_if_its_peer_allows_it() {
    use crate::agent_grants::{BrowserTarget, GrantSubject};
    for (peer, approve_site, readable) in [
        (Some("10.0.0.4"), false, false),
        (None, false, false),
        (Some("8.8.8.8"), false, true),
        (Some("10.0.0.4"), true, true),
        (None, true, true),
    ] {
        let case = format!("peer {peer:?}, site approved {approve_site}");
        let f = Fixture::new();
        let store = f.planes.management.unified_agent_grants().unwrap();
        let mut subjects = vec![GrantSubject::AllSites];
        if approve_site {
            subjects.push(GrantSubject::Origin(SITE.into()));
        }
        for subject in subjects {
            super::agent_enforcement::seed_level(store, BrowserTarget::UserBrowser, subject, 2);
        }
        let tab = f.claim(1).await;
        page(&f, "Go", &["type", "password"], true);
        f.state.lock().unwrap().main_peer = peer;
        assert_eq!(call(&f, &tab, "present").await["outcome"], "presented");
        f.state.lock().unwrap().captures.clear();
        let held = f.call(1, page_scroll(&tab, "down"), "deny").await.0;
        assert_eq!(held["reason"], "human_in_control", "{case}: {held}");
        assert_eq!(held["input_dispatched"], false, "{case}: {held}");
        assert_eq!(
            held.get("needs_person").is_some(),
            readable,
            "{case}: {held}"
        );
        let captures = f.state.lock().unwrap().captures.clone();
        assert_eq!(!captures.is_empty(), readable, "{case}: {captures:?}");
    }
}

/// A page without any field to fill in, whose only control is `name`.
fn page_with_control(fixture: &Fixture, role: &str, name: &str, disabled: bool) {
    page(fixture, name, &["type", "text"], true);
    let mut state = fixture.state.lock().unwrap();
    let nodes = &mut state.ax_override.as_mut().unwrap()["nodes"];
    nodes[1]["role"]["value"] = json!(role);
    if disabled {
        nodes[1]["properties"] =
            json!([{"name":"disabled","value":{"type":"boolean","value":true}}]);
    }
}

#[tokio::test]
async fn a_page_that_waits_only_for_a_passkey_is_reported() {
    let f = Fixture::new();
    let tab = f.claim(1).await;
    for (role, name, disabled, asks) in [
        ("button", "Use passkey", false, true),
        ("link", "Use a security key", false, true),
        ("menuitem", "Continue with passkey", false, true),
        ("button", "Use passkey", true, false),
        ("heading", "Use passkey", false, false),
        ("StaticText", "Use passkey", false, false),
        ("button", "Add a passkey", false, false),
        ("link", "Passkeys", false, false),
        ("link", "Sign in", false, false),
    ] {
        page_with_control(&f, role, name, disabled);
        for action in ["snapshot", "screenshot"] {
            let reply = call(&f, &tab, action).await;
            assert_eq!(reply["outcome"], "ok", "{role} {name}: {reply}");
            let expected = asks.then(|| json!({"kind":"sign_in","site":SITE}));
            assert_eq!(
                reply.get("needs_person"),
                expected.as_ref(),
                "{role} {name}, disabled {disabled}: {reply}"
            );
        }
    }
    page_with_control(&f, "button", "Sign out", false);
    let _ = call(&f, &tab, "snapshot").await;
    page_with_control(&f, "button", "Use passkey", false);
    let reply = call(&f, &tab, "snapshot").await;
    assert_eq!(reply["needs_person"]["kind"], "confirm", "{reply}");
}

#[tokio::test]
async fn opening_a_page_that_waits_for_a_passkey_reports_it_once_the_page_can_be_read() {
    for readable in [true, false] {
        let f = Fixture::new();
        let tab = f.claim(1).await;
        page_with_control(&f, "button", "Use passkey", false);
        f.state.lock().unwrap().observer_lost_on_navigate = !readable;
        for request in [
            json!({"browser":"user","action":"open_tab","url":"https://example.com/confirm"}),
            json!({"browser":"user","action":"navigate","tab":tab,"url":"https://example.com/confirm",
                "intent":"open settings","severity":{"tier":1,"credential":false,"financial":false}}),
        ] {
            f.state.lock().unwrap().observer_unavailable = false;
            let reply = f.call(1, request, "allow_30m").await.0;
            assert_eq!(reply["outcome"], "ok", "{reply}");
            if readable {
                assert_eq!(
                    reply["needs_person"],
                    json!({"kind":"sign_in","site":SITE}),
                    "{reply}"
                );
                assert_eq!(reply["remedy"], REMEDY, "{reply}");
                continue;
            }
            // Nothing on the page was read, so the reply asks for a snapshot,
            // and that one reports the prompt.
            assert!(reply.get("needs_person").is_none(), "{reply}");
            assert_eq!(reply["observer_available"], false, "{reply}");
            f.state.lock().unwrap().observer_unavailable = false;
            let read = call(&f, reply["tab"].as_str().unwrap(), "snapshot").await;
            assert_eq!(read["needs_person"]["kind"], "sign_in", "{read}");
        }
    }
}

#[tokio::test]
async fn a_handoff_for_a_passkey_ends_when_the_person_has_confirmed() {
    for ends_by_read in [true, false] {
        let f = Fixture::new();
        let tab = f.claim(1).await;
        page_with_control(&f, "button", "Use passkey", false);
        let read = call(&f, &tab, "snapshot").await;
        assert_eq!(read["needs_person"]["kind"], "sign_in", "{read}");
        assert_eq!(call(&f, &tab, "present").await["outcome"], "presented");
        let held = f.call(1, page_scroll(&tab, "down"), "deny").await.0;
        assert_eq!(held["reason"], "human_in_control", "{held}");
        assert_eq!(held["needs_person"]["kind"], "sign_in", "{held}");

        // While Chrome asks for the passkey, the page shows its button
        // disabled. The person isn't done yet.
        page_with_control(&f, "button", "Use passkey", true);
        let waiting = call(&f, &tab, "snapshot").await;
        assert!(waiting.get("needs_person").is_none(), "{waiting}");
        let held = f.call(1, page_scroll(&tab, "down"), "deny").await.0;
        assert_eq!(held["reason"], "human_in_control", "{held}");
        assert!(!f.state.lock().unwrap().scrolled);

        page_with_control(&f, "button", "Add a passkey", false);
        if ends_by_read {
            f.state.lock().unwrap().tabs.get_mut(&tab).unwrap().loader += 1;
            let done = call(&f, &tab, "snapshot").await;
            assert!(done.get("needs_person").is_none(), "{done}");
            assert_eq!(call(&f, &tab, "resume").await["outcome"], "no_handoff");
        }
        let scrolled = f.call(1, page_scroll(&tab, "down"), "deny").await.0;
        assert_eq!(scrolled["outcome"], "ok", "{scrolled}");
        assert_eq!(call(&f, &tab, "resume").await["outcome"], "no_handoff");
    }
}
