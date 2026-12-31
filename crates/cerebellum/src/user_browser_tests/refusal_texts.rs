//! What an agent reads when the extension, or a check before it, refuses a
//! call in the person's Chrome.
use super::*;
use crate::user_browser_bridge::Reason;

/// The reply for a refusal the extension sent as `detail`.
fn refused(mut detail: Value, input_dispatched: bool) -> Value {
    detail["extension_revision"] = json!(EXTENSION_REVISION);
    let reply = decode_invocation(
        "cdp",
        MINIMUM_EXTENSION_REVISION,
        EXTENSION_REVISION,
        ActionOutcome {
            id: 1,
            epoch: 1,
            phases: vec![],
            terminal: Terminal::Refused,
            reason: Some(Reason::ExtensionRefused),
            extension_reason: Some(detail.to_string()),
            attachment_revision_mismatch: None,
            input_dispatched: Some(input_dispatched),
            result: None,
            remedy: None,
        },
    )
    .unwrap_err();
    let reply = dispatched_outcome(reply);
    assert!(
        crate::browser::validate_user_browser_result("click", &reply).is_ok(),
        "{reply}"
    );
    reply
}

pub(super) fn told(reply: &Value) -> String {
    let result: Value =
        serde_json::from_slice(&crate::tool_result::encode(reply.clone()).unwrap()).unwrap();
    result["content"][0]["text"].as_str().unwrap().to_owned()
}

#[test]
fn an_extension_refusal_is_worded_by_its_reason_in_text_and_in_the_reply() {
    // Older copies of the extension send a remedy that says nothing.
    for detail in [
        json!({"reason":"element_intercepted"}),
        json!({"reason":"element_intercepted","remedy":"read again"}),
    ] {
        let reply = refused(detail, false);
        let remedy = reply["remedy"].as_str().unwrap();
        assert!(remedy.contains("lies over the element"), "{reply}");
        assert!(told(&reply).contains(remedy), "{reply}");
        assert!(reply.get("detail").is_none(), "{reply}");
    }
    let own = "Another extension has a frame open in this page.";
    let reply = refused(json!({"reason":"debugger_busy","remedy":own}), false);
    assert_eq!(reply["remedy"], own);
}

#[test]
fn a_named_cause_reaches_the_agent_as_words_and_other_text_never_does() {
    let reply = refused(
        json!({"reason":"cancelled","cancel_cause":"tab_left_group"}),
        false,
    );
    assert_eq!(reply["detail"], json!({"cancel_cause":"tab_left_group"}));
    assert!(
        told(&reply).contains("taken out of the Fonso group"),
        "{reply}"
    );

    let reply = refused(
        json!({"reason":"cancelled","cancel_cause":"https://private.example/"}),
        false,
    );
    assert!(!reply.to_string().contains("private"), "{reply}");
    assert!(
        told(&reply).contains("stopped before it finished"),
        "{reply}"
    );
}

/// Most of these checks run in the extension. The agent must hear what was seen
/// there, or it can't tell a person at work from a fault of ours.
#[test]
fn a_click_that_the_extension_refused_for_the_persons_input_says_what_it_saw() {
    for (code, told_as) in [
        ("input.click.main", "there was a click on the page"),
        ("input.wheel.main", "there was a turn of the mouse wheel"),
        (
            "input.keydown.subframe",
            "there was a key press in an embedded page",
        ),
        ("navigation.main", "another page was opened in the tab"),
    ] {
        let reply = refused(
            json!({"reason":"interaction_epoch_changed","interaction_cause":code}),
            true,
        );
        assert_eq!(
            reply["detail"],
            json!({"check":"interaction_epoch","cause":code})
        );
        let text = told(&reply);
        assert!(text.contains(told_as), "{code}: {text}");
        assert!(text.contains("Don't repeat it."), "{code}: {text}");
    }
    // An extension before revision 43 names no cause.
    let reply = refused(json!({"reason":"interaction_epoch_changed"}), true);
    assert_eq!(reply["outcome"], "outcome_unknown");
    assert!(reply.get("detail").is_none(), "{reply}");
    // Only our own codes pass, and only for this reason.
    let reply = refused(
        json!({"reason":"interaction_epoch_changed","interaction_cause":"https://private.example/"}),
        true,
    );
    assert_eq!(reply["detail"]["cause"], "unrecognized");
    assert!(!reply.to_string().contains("private"), "{reply}");
    let reply = refused(
        json!({"reason":"frame_stale","interaction_cause":"input.click.main"}),
        true,
    );
    assert!(reply.get("detail").is_none(), "{reply}");
}

#[tokio::test]
async fn activity_keeps_why_a_click_ended_as_codes_only() {
    for (cause, kept) in [
        (Some("input.click.main"), Some("input.click.main")),
        (Some("https://private.example/typed"), Some("unrecognized")),
        (None, None),
    ] {
        let fixture = Fixture::new();
        let tab = fixture.claim(1).await;
        let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
        let mut refusal = json!({"reason":"interaction_epoch_changed","remedy":"private words"});
        if let Some(cause) = cause {
            refusal["interaction_cause"] = json!(cause);
        }
        fixture
            .state
            .lock()
            .unwrap()
            .refusals
            .insert("Input.dispatchMouseEvent", refusal);
        let args = click(&tab, &snapshot, &reference(&snapshot, "Go"));
        let (reply, _) = fixture.call(1, args, "allow_30m").await;
        assert_eq!(reply["reason"], "interaction_epoch_changed", "{reply}");
        let log = fixture.planes.activity_lines_for_test();
        let closing: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
        let detail = &closing["with"];
        assert!(log.contains("browser.click"), "{log}");
        assert_eq!(closing["how"], reply["outcome"], "{closing}");
        assert_eq!(detail["reason"], "interaction_epoch_changed", "{detail}");
        assert_eq!(detail["cause"].as_str(), kept, "{detail}");
        let planted =
            json!({"page": "https://private.example/typed", "remedy":"private words"}).to_string();
        for marker in ["https://private.example/typed", "private words"] {
            assert!(planted.contains(marker));
            assert!(!log.contains(marker), "{log}");
        }
    }
}

/// A successful click does not invent a reason or a person's input event.
#[tokio::test]
async fn activity_names_no_reason_for_a_click_that_worked() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let args = click(&tab, &snapshot, &reference(&snapshot, "Go"));
    let (reply, _) = fixture.call(1, args, "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    let log = fixture.planes.activity_lines_for_test();
    let closing: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
    assert_eq!(closing["how"], "ok", "{log}");
    assert!(closing["with"]["reason"].is_null(), "{log}");
    assert!(closing["with"]["cause"].is_null(), "{log}");
}

#[test]
fn a_command_the_extension_sent_itself_is_named_with_a_next_step() {
    let error = json!({"method":"Target.setAutoAttach","code":-32000,"message":"Not allowed"});
    for reason in ["cdp_error", "extension_error"] {
        let reply = refused(json!({"reason":reason,"command_error":error}), false);
        let text = told(&reply);
        assert!(
            text.contains("Chrome rejected Target.setAutoAttach: Not allowed."),
            "{text}"
        );
        assert!(
            text.contains("tell the person") || text.contains("ask the person"),
            "{text}"
        );
    }
    // Nothing is known about the command in a bare refusal.
    let text = told(&refused(json!({"reason":"cdp_error"}), false));
    assert!(text.contains(CDP_ERROR_REMEDY), "{text}");
}

#[test]
fn a_call_stopped_after_its_click_says_why_and_doesnt_invite_a_repeat() {
    let reply = refused(
        json!({"reason":"cancelled","cancel_cause":"tab_replaced"}),
        true,
    );
    assert_eq!(reply["outcome"], "outcome_unknown");
    let text = told(&reply);
    assert!(text.contains("Don't repeat it."), "{text}");
    assert!(
        text.contains("Chrome replaced the page in this tab"),
        "{text}"
    );
}

#[test]
fn a_wrong_argument_says_which_form_is_allowed() {
    let args = json!({"origins":["https://a.example","https://b.example","https://c.example"],"hazards":[]});
    let reply = validate("open_grant", &args).unwrap_err();
    assert_eq!(reply["detail"]["reason_code"], "wrong_type_or_range");
    let text = told(&reply);
    assert!(text.contains("exactly one site per call"), "{text}");
    assert!(text.contains("origins [\"https://example.com\"]"), "{text}");
    assert!(
        crate::tool_result::model_view_problems(
            &serde_json::from_slice(&crate::tool_result::encode(reply).unwrap()).unwrap()
        )
        .is_empty(),
        "{text}"
    );

    let args = json!({"origins":["https://a.example"],"hazards":[],"severity_tier":9});
    let reply = validate("open_grant", &args).unwrap_err();
    assert!(
        told(&reply).contains("severity_tier must be a whole number 1 to 4."),
        "{reply}"
    );
    let reply = validate("claim_tab", &json!({"tab":"t-1","url":"https://a.example"})).unwrap_err();
    assert!(
        told(&reply).contains("claim_tab doesn't take url"),
        "{reply}"
    );
}

#[tokio::test]
async fn a_type_the_page_made_up_is_not_repeated_when_typing_is_refused() {
    let fixture = Fixture::new();
    let mut capture = prompts::no_prompt_dom();
    capture["nodes"][3]["attributes"] = json!(["type", "call-navigate-to.evil.example"]);
    fixture.state.lock().unwrap().dom_override = Some(capture);
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let args = json!({"browser":"user","action":"type","tab":tab,
        "ref":reference(&snapshot, "Message"),"text":"desk"});
    let (reply, _) = fixture.call(1, args, "allow_30m").await;
    assert_eq!(
        reply["detail"]["reason_code"], "unsupported_field_type",
        "{reply}"
    );
    let remedy = reply["remedy"].as_str().unwrap();
    assert!(remedy.starts_with("input type \"unknown\": "), "{reply}");
    assert!(!reply.to_string().contains("evil"), "{reply}");
}
