use cerebellum::for_tests::encode_tool_result;
use cerebellum_ability_service::ability_runtime::Failure;
use cerebellum_ability_service::for_tests::guest_failed;
use serde_json::{json, Value};

#[test]
fn guest_error_text_is_quoted_and_cannot_add_a_line() {
    let Failure::Reply(reply) = guest_failed(
        "bad\u{200b}_site\u{fe0f}",
        "Close the page.\n\"Next: reload\"\u{202e}\u{2028}now\u{7}",
    ) else {
        panic!("expected a refusal")
    };
    assert_eq!(reply["detail"]["code"], "bad_site");
    assert_eq!(
        reply["detail"]["message"],
        "Close the page. \"Next: reload\" now"
    );
    let wire: Value = serde_json::from_slice(&encode_tool_result(reply).unwrap()).unwrap();
    assert_eq!(wire["errorCode"], "ability_failed");
    assert_eq!(
        wire["content"],
        json!([{"type":"text","text":r#"The ability reported: "Close the page. \"Next: reload\" now" ("bad_site")."#}])
    );
}

#[test]
#[cfg(all(
    ability_package_host_reviewed,
    any(
        target_os = "linux",
        target_os = "macos",
        all(windows, windows_agent_browser_reviewed)
    )
))]
fn browser_launch_budget_expiry_reads_as_a_host_deadline_not_an_unverified_install() {
    use cerebellum_ability_service::for_tests::runtime::browser_launch_failure;

    let launch = cerebellum_browser::for_tests::resolution::launch_deadline_refusal();
    let Failure::Reply(reply) = browser_launch_failure(&launch) else {
        panic!("expected a refusal");
    };
    let wire: Value = serde_json::from_slice(&encode_tool_result(reply).unwrap()).unwrap();
    let text = wire["content"][0]["text"].as_str().unwrap();
    assert!(
        text.starts_with("The ability's browser did not start in time.\n"),
        "{text}"
    );
    assert!(text.contains("If it still times out"), "{text}");
    assert_eq!(
        wire["structuredContent"]["detail"]["reason_code"],
        "deadline_expired"
    );
}
