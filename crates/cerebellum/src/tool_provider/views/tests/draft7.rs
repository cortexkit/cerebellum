use super::*;

const BROWSER_ROW: &str = include_str!("../../../../resources/tool-views/draft7/browser-row.ui");
const BROWSER_PAGE: &str = include_str!("../../../../resources/tool-views/draft7/browser-page.ui");
const COMPUTER_ROW: &str = include_str!("../../../../resources/tool-views/draft7/computer-row.ui");
const COMPUTER_PAGE: &str =
    include_str!("../../../../resources/tool-views/draft7/computer-page.ui");
const CATALOG_DIGEST: &str =
    "sha256:ec7d53365fa0d805076e5d8b4e73a09f62b9368395459a1c4ebbc2f44bec4296";

// Build candidates from the kept manifests so the catalog transition replaces
// only templates. The provider keeps serving the previous catalog until the
// readers and apps move to the new one.
fn candidate(mut kept: ViewManifest) -> ViewManifest {
    let tool = kept.tool.as_ref().unwrap();
    let (row, page) = match tool.name.as_str() {
        flat_tools::BROWSER_USE => (BROWSER_ROW, BROWSER_PAGE),
        flat_tools::COMPUTER_USE => (COMPUTER_ROW, COMPUTER_PAGE),
        tool => panic!("no draft view for {tool}"),
    };
    // Older browser inputs have no key property, so they cannot reference it.
    let row = if tool.name == flat_tools::BROWSER_USE
        && tool.input_schema["properties"].get("key").is_some()
    {
        std::borrow::Cow::Owned(row.replacen(
            "input.action == \"press_key\" ? \"Press key\" : ",
            "input.action == \"press_key\" ? \"Press key: \" + (input.key ?? \"\") : ",
            1,
        ))
    } else {
        std::borrow::Cow::Borrowed(row)
    };
    for (profile, source) in [("row", row.as_ref()), ("page", page)] {
        kept.template[profile]["source"] = json!(source);
        kept.template[profile]["catalog"]["digest"] = json!(CATALOG_DIGEST);
    }
    kept.with_template_revision(10)
}

fn browser_samples() -> Vec<Value> {
    let input = json!({"action":"navigate","url":"https://demo:private-password@example.test:8443/private-path?q=private-query#private-fragment"});
    let record = |outcome: &str, reason: Option<&str>| {
        let mut record = json!({
            "plane":"browser", "action":"navigate", "site":"https://example.test:8443",
            "outcome":outcome, "durationMs":1250, "queuedMs":15,
        });
        if let Some(reason) = reason {
            record["reason"] = json!(reason);
        }
        record
    };
    vec![
        json!({"input":input,"output":"Navigation requested.\nThe tab is ready."}),
        json!({"input":input,"record":record("success",None),"output":"private-page-text"}),
        json!({"input":input,"record":record("held",Some("consent"))}),
        json!({"input":input,"record":record("held",Some("login_handoff"))}),
        json!({"input":input,"record":record("error",Some("invalid_request"))}),
        json!({"input":input,"record":record("partial",Some("outcome_unknown"))}),
        json!({"input":input,"record":record("held",Some("consent")),
               "completion":{"outcome":"error","reason":"consent_declined"}}),
        json!({"input":input,"record":record("held",Some("login_handoff")),
               "completion":{"outcome":"success","site":"https://example.test"}}),
        json!({"input":{"action":"type","text":"private-typed-text"},
               "record":{"plane":"browser","action":"type","outcome":"success","durationMs":55,"queuedMs":0}}),
    ]
}

fn computer_samples() -> Vec<Value> {
    let input = json!({"action":"press_element","app":"com.apple.finder","element_id":"element-1"});
    let record = |outcome: &str, reason: Option<&str>| {
        let mut record = json!({
            "plane":"computer", "action":"press_element", "app":"com.apple.finder",
            "outcome":outcome, "durationMs":240, "queuedMs":0,
        });
        if let Some(reason) = reason {
            record["reason"] = json!(reason);
        }
        record
    };
    let success = json!({
        "plane":"computer","action":"read_state","app":"com.apple.finder",
        "outcome":"success","durationMs":4500,"queuedMs":0,
    });
    vec![
        json!({"input":input,"output":"Pressed the requested element.\nThe app replied."}),
        json!({"input":{"action":"read_state","target":"Finder"},"record":success,"output":"private-screen-text"}),
        json!({"input":input,"record":record("held",Some("consent"))}),
        json!({"input":input,"record":record("error",Some("screen_locked"))}),
        json!({"input":input,"record":record("partial",Some("outcome_unknown"))}),
        json!({"input":input,"record":record("held",Some("consent")),
               "completion":{"outcome":"error","reason":"consent_expired"}}),
        json!({"input":{"action":"write_text","text":"private-typed-text","element_id":"element-1"},
               "record":{"plane":"computer","action":"write_text","outcome":"success","durationMs":55,"queuedMs":0}}),
    ]
}

#[test]
fn candidates_replace_only_templates_on_every_kept_pin() {
    let kept = published();
    let request = json!({"pins": kept.keys().collect::<Vec<_>>()});
    let served = answer(request.as_object().unwrap()).unwrap();
    for (pin, old) in kept {
        let next = candidate(old.clone());
        assert!(next.check_pin(&pin).unwrap(), "{pin}");
        assert!(next.template_revision > old.template_revision, "{pin}");
        assert_eq!(next.record_schema, old.record_schema, "{pin}");
        assert_eq!(next.reads, old.reads, "{pin}");
        assert_eq!(next.tool, old.tool, "{pin}");
        assert_eq!(served["views"][&pin], serde_json::to_value(&old).unwrap());
        for profile in ["row", "page"] {
            assert_ne!(
                next.template[profile]["source"],
                old.template[profile]["source"]
            );
            assert_ne!(
                next.template[profile]["catalog"],
                old.template[profile]["catalog"]
            );
        }
    }
}

/// Write one checker document for each exact pin, including the historical
/// schemas. The document name is only an index; use its `pin` to tag samples.
#[test]
#[ignore = "explicit fixture generator"]
fn export_draft7_checker_inputs() {
    let output = std::env::var_os("CK_TOOL_VIEW_CHECK_OUTPUT").expect("set the output directory");
    let output = std::path::Path::new(&output);
    std::fs::create_dir_all(output).unwrap();
    for (index, (pin, kept)) in published().into_iter().enumerate() {
        let view = candidate(kept);
        let tool = view.tool.as_ref().unwrap();
        let (plane, samples) = match tool.name.as_str() {
            flat_tools::BROWSER_USE => ("browser", browser_samples()),
            flat_tools::COMPUTER_USE => ("computer", computer_samples()),
            _ => unreachable!(),
        };
        let check = json!({
            "input_schema": tool.input_schema,
            "pin": pin,
            "view": view,
            "samples": samples,
        });
        std::fs::write(
            output.join(format!("{plane}-{index}-check.json")),
            format!("{}\n", serde_json::to_string_pretty(&check).unwrap()),
        )
        .unwrap();
    }
}
