//! What the agent's own browser tells the agent while a website permission
//! card waits for the person, on every surface that can leave one waiting.

use super::*;

/// The next step a waiting website card gives, written out here so the
/// expected replies do not reuse the code under test.
const REMEDY: &str =
    "Wait for the person's answer. If the request was stopped, re-read before acting.";

/// Already granted before the request, so the card leaves it out.
const COVERED: &str = "https://covered.example.org";
/// The site the card asks about.
const ASKED: &str = "https://asked.example.net";

#[derive(Clone, Copy, Debug)]
enum Surface {
    /// `open_grant` on the head's own route, which replies without waiting.
    Ahead,
    /// The same `open_grant` again while the first card still waits.
    AheadRetry,
    /// `open_grant` in a codemode run that holds the call.
    HeldAhead,
    /// A second held `open_grant` while the first card still waits.
    HeldAheadRetry,
    /// A navigation on the head's route whose card is still open when the
    /// call stops waiting.
    InCall,
    /// The same navigation in a codemode run that holds the call.
    HeldInCall,
    /// `open_grant` in a codemode run whose route does not read held
    /// replies, which refuses it and names the site the card asks about.
    UnsupportedAhead,
}

fn ask_ahead(key: Option<&str>) -> Value {
    let mut request = json!({"name":"browser_use","arguments":{
        "action":"open_grant","origins":[COVERED, ASKED],"severity_tier":2,"hazards":[]}});
    if let Some(key) = key {
        request["call_key"] = json!(key);
    }
    request
}

fn navigate_asked(key: Option<&str>) -> Value {
    let mut request = json!({"name":"browser_use","arguments":{
        "action":"navigate","url":format!("{ASKED}/next"),"wait":"none","read_page":true,
        "severity":{"tier":3,"credential":false,"financial":false},"intent":"open the asked page"}});
    if let Some(key) = key {
        request["call_key"] = json!(key);
    }
    request
}

/// The structured result says only that approval is pending, which request
/// the person was shown and what to do next. A browser action's result also
/// carries the `context` its result schema requires, which describes the
/// browser, not the request.
fn assert_waiting(structured: &Value, ask_id: &str) {
    let mut expected = json!({
        "outcome": "consent_pending",
        "ask_id": ask_id,
        "remedy": REMEDY,
    });
    if let Some(context) = structured.get("context") {
        expected["context"] = context.clone();
    }
    assert_eq!(*structured, expected);
    assert_no_offer(&structured.to_string());
}

/// Neither requested site, nor any word of the levels and choices the card
/// offers, appears.
fn assert_no_offer(said: &str) {
    for word in [
        "covered.example.org",
        "asked.example.net",
        "Full",
        "Edit",
        "all public websites",
        "hazard",
        "severity",
        "tier",
        "mutate",
        "credential",
        "financial",
    ] {
        assert!(!said.contains(word), "{word} in {said}");
    }
}

/// A tool-result/v1 reply for a waiting card: its text and structured result
/// name only the request and the next step. A held reply also keeps the
/// fields the held call is routed by: the request id, the kind of card, and
/// the first site the card asks about, which is never an already covered one.
fn assert_waiting_result(reply: &Value, ask_id: &str, held_kind: Option<&str>) {
    match held_kind {
        Some(_) => assert_held(reply, "consent"),
        None => {
            assert!(reply.get("held").is_none(), "{reply}");
            // A route that cannot hold the call reads a waiting card as a
            // result that did not run, as it always has.
            assert_eq!(reply["errorCode"], "consent_pending", "{reply}");
            let decoded: result::ToolResult = serde_json::from_value(reply.clone()).unwrap();
            result::validate(&decoded).unwrap();
        }
    }
    assert_waiting(&reply["structuredContent"], ask_id);
    let [text] = reply["content"].as_array().unwrap().as_slice() else {
        panic!("one text part: {reply}")
    };
    let text = text["text"].as_str().unwrap();
    assert_eq!(
        text,
        format!("Waiting for the person to answer a consent question (ask_id {ask_id}).\n{REMEDY}")
    );
    assert_no_offer(text);
    if let Some(kind) = held_kind {
        let detail = &reply["held"]["detail"];
        assert_eq!(detail["ask_id"], ask_id, "{reply}");
        assert_eq!(detail["kind"], kind, "{reply}");
        assert_eq!(detail["origin"], ASKED, "{reply}");
    }
}

/// The refusal a route that does not read held replies gets names the site
/// the card asks about, not the first site the agent named, which was covered.
fn assert_unsupported(reply: &Value, ask_id: &str) {
    assert_eq!(reply["errorCode"], "held_unsupported", "{reply}");
    assert!(reply.get("held").is_none(), "{reply}");
    assert_eq!(
        reply["structuredContent"]["detail"],
        json!({"action":"open_grant","ask_id":ask_id,"origin":ASKED,"step":"consent"}),
        "{reply}"
    );
}

async fn waiting_fixture() -> (Planes, tests::ScriptedConsent) {
    let consent = tests::ScriptedConsent::new();
    consent
        .script
        .report_features(Some(cingulate_client::features::CingulateFeatures {
            option_group: true,
            card_picks: true,
            ..Default::default()
        }));
    let (planes, _, _) = fixture_service(&consent, Planes::short_test_browser_config(), None).await;
    // The head's own route reads tool-result/v1 too, so its direct replies
    // have the text an agent reads.
    let mut head = planes.routes.get(8, 3).unwrap();
    head.consumer_capabilities
        .push(TOOL_RESULT_V1_CAPABILITY.into());
    planes.routes.insert(8, 3, head);
    {
        let mut approvals = planes.approvals.write().unwrap();
        approvals.website_access = crate::website_access::WebsiteAccessMode::FullSite;
        approvals.browser_all_sites = true;
    }
    let store = planes.management.agent_grants();
    let holder = permission_scope::authorizing_holder(&planes.routes.get(8, 3).unwrap()).unwrap();
    let now = store.now_ms();
    store
        .upsert(
            agent_grants::AgentGrant {
                id: String::new(),
                holder,
                subject: agent_grants::GrantSubject::Origin(COVERED.into()),
                browser_target: Some(agent_grants::BrowserTarget::AgentProfile),
                machine_uuid: store.machine_uuid().unwrap().into(),
                granted_at_ms: now,
                expires_at_ms: None,
                card_ref: Some("earlier-answer".into()),
                max_level: 3,
                hazards: vec![],
                team_id: None,
                designated_requirement: None,
            },
            now,
        )
        .unwrap();
    (planes, consent)
}

/// The card offers Full site access on the named site and Edit on eligible
/// public sites, and one of the two requested sites is already covered. The
/// reply the agent reads while the person decides names none of that, in the
/// plain reply, the held structured result or its text, including when the
/// agent asks again before the first card is answered.
#[tokio::test]
async fn a_waiting_website_card_tells_the_agent_only_the_request_and_the_next_step() {
    use cingulate_client::wire::CONSENT_REQUEST;
    for surface in [
        Surface::UnsupportedAhead,
        Surface::Ahead,
        Surface::AheadRetry,
        Surface::HeldAhead,
        Surface::HeldAheadRetry,
        Surface::InCall,
        Surface::HeldInCall,
    ] {
        let (planes, consent) = waiting_fixture().await;
        let store = planes.management.agent_grants();
        let before = store.live_rows(None, store.now_ms()).unwrap();
        assert_eq!(before.len(), 1);
        assert_eq!(
            before[0].subject,
            agent_grants::GrantSubject::Origin(COVERED.into())
        );
        let id = "waiting-card";
        let (requests, held_kind) = match surface {
            Surface::Ahead => (vec![(8, ask_ahead(None))], None),
            Surface::AheadRetry => (vec![(8, ask_ahead(None)), (8, ask_ahead(None))], None),
            Surface::HeldAhead => (
                vec![(9, ask_ahead(Some("first")))],
                Some("website_access_in_advance"),
            ),
            Surface::HeldAheadRetry => (
                vec![(9, ask_ahead(Some("first"))), (9, ask_ahead(Some("again")))],
                Some("website_access_in_advance"),
            ),
            Surface::InCall => (vec![(8, navigate_asked(None))], None),
            Surface::HeldInCall => (
                vec![(9, navigate_asked(Some("held")))],
                Some("website_access_in_call"),
            ),
            Surface::UnsupportedAhead => (vec![(9, ask_ahead(Some("old-carrier")))], None),
        };
        if matches!(surface, Surface::UnsupportedAhead) {
            let mut run = planes.routes.get(9, 3).unwrap();
            run.consumer_capabilities = vec![TOOL_RESULT_V1_CAPABILITY.into()];
            planes.routes.insert(9, 3, run);
        }
        if matches!(surface, Surface::InCall) {
            // The call waits on the card, which is still open when it stops.
            consent.raises(id).unanswered(id);
        } else if held_kind.is_some() {
            // The program resumes on the answer, so its card stays attached.
            consent.raises(id);
        } else {
            detach(&consent, id);
        }
        let mut replies = Vec::new();
        for (corr, (channel, request)) in (3..).zip(requests) {
            if !replies.is_empty() {
                // A call that finds the card still waiting reads the
                // answers feed first; nobody has answered.
                consent.feed(json!([]));
            }
            let reply = decode(exchange(&planes, channel, corr, request).await);
            if matches!(surface, Surface::UnsupportedAhead) {
                assert_unsupported(&reply, id);
            } else {
                assert_eq!(
                    reply["structuredContent"].get("context").is_some(),
                    matches!(surface, Surface::InCall | Surface::HeldInCall),
                    "{surface:?}: {reply}"
                );
                assert_waiting_result(&reply, id, held_kind);
            }
            replies.push(reply);
        }
        // One card was put to the person, and it keeps the terms and the
        // site the reply leaves out.
        let cards = consent.cards();
        assert_eq!(cards.len(), 1, "{surface:?}: {replies:?}");
        assert_eq!(
            consent
                .script
                .methods()
                .iter()
                .filter(|method| method.as_str() == CONSENT_REQUEST)
                .count(),
            1,
            "{surface:?}"
        );
        let card = &cards[0];
        assert_eq!(
            card["scope"],
            json!({"origins":[ASKED],"tier":4,"hazards":crate::authorization::HazardClass::ALL}),
            "{surface:?}"
        );
        let options = card["options"].as_array().unwrap();
        let site = options.iter().find(|o| o["id"] == "allow_30m").unwrap();
        assert_eq!(
            site["label"],
            "Allow on asked.example.net for up to 30 minutes, without subdomains"
        );
        assert_eq!(site["detail"], "Full site access: Read, click, fill in forms and make lasting changes. This includes saving, sending, posting and submitting sign-in forms, payment forms and forms the browser can't fully check. Ends early if Browser and Computer Use restarts.");
        assert_eq!(
            card["prompt"],
            "Fonso's own browser: allow Full site access on the sites named on this card, including sign-in and payment forms, or Edit on all public websites?",
            "{surface:?}"
        );
        // Nothing is granted while the card waits: only the earlier grant.
        assert_eq!(
            store.live_rows(None, store.now_ms()).unwrap(),
            before,
            "{surface:?}"
        );
    }
}
