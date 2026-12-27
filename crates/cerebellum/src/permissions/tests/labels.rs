use super::*;
use crate::authorization::HazardClass;

fn phrase(code: &str, values: Value) -> Value {
    json!({"code": code, "values": values})
}

#[tokio::test]
async fn provider_site_labels_explain_access_without_internal_tiers() {
    for (level, access, access_word) in [
        (1, "Read only", "read_only"),
        (2, "Browse", "browse"),
        (3, "Edit", "edit"),
        (
            4,
            "Read, fill in forms and make lasting changes",
            "read_and_change",
        ),
    ] {
        let exact = phrase(
            "site_without_subdomains_in_browser",
            json!({"site":"github.com","browser":"own"}),
        );
        let subdomains = phrase(
            "site_with_subdomains_in_browser",
            json!({"site":"github.com","browser":"own"}),
        );
        for (subject, site, reach, scope, scope_words) in [
            (
                GrantSubject::Origin("https://github.com".into()),
                "github.com",
                "exact",
                "github.com without its subdomains, in the Fonso's own browser.",
                exact,
            ),
            (
                GrantSubject::Domain("github.com".into()),
                "github.com and its subdomains",
                "with_subdomains",
                "github.com and its subdomains, in the Fonso's own browser. Only over HTTPS on the standard port (443).",
                json!({"join":"sentences","of":[subdomains, {"code":"only_over_https"}]}),
            ),
        ] {
            let mut grant = row("site", head("agent-alf"), subject, None, "card");
            grant.max_level = level;
            let (planes, _, _, _) = fixture(vec![grant]);
            let (ty, reply) = call(&planes, aggregator(), LIST, json!({})).await;
            assert_eq!(ty, FrameType::Response);
            assert_eq!(
                reply,
                json!({"grants":[{
                    "id":"site", "agent_id":"agent-alf", "module":"cerebellum", "card_ref":"card",
                    "holder":{"kind":"agent","agent_id":"agent-alf"}, "scope":"site",
                    "granted_at_ms":1_000_000, "subject_label":format!("{site}: {access}"), "scope_label":scope,
                    "words":{
                        "subject_label":phrase("website_permission", json!({"site":"github.com","reach":reach,"access":access_word})),
                        "scope_label":scope_words,
                    },
                }]}),
            );
        }
    }
}

#[tokio::test]
async fn provider_site_labels_describe_disclosed_form_hazards() {
    for (hazards, choices, consent) in [
        (
            vec![HazardClass::CredentialFormSubmit],
            vec!["sign_in"],
            "sign-in forms",
        ),
        (
            vec![HazardClass::FinancialFormSubmit],
            vec!["payment"],
            "payment forms",
        ),
        (
            vec![HazardClass::UnverifiedFormContents],
            vec!["unchecked"],
            "forms the browser can't fully check",
        ),
        (
            vec![
                HazardClass::CredentialFormSubmit,
                HazardClass::FinancialFormSubmit,
                HazardClass::UnverifiedFormContents,
            ],
            vec!["sign_in", "payment", "unchecked"],
            "sign-in forms, payment forms and forms the browser can't fully check",
        ),
    ] {
        let mut grant = row(
            "site",
            head("agent-alf"),
            GrantSubject::Origin("https://github.com".into()),
            Some(END),
            "card",
        );
        grant.max_level = 4;
        let (access, access_word) = if hazards.len() == HazardClass::ALL.len() {
            ("Full site access", "full")
        } else {
            (
                "Read, fill in forms and make lasting changes",
                "read_and_change",
            )
        };
        grant.hazards = hazards;
        let (planes, _, _, _) = fixture(vec![grant]);
        let (ty, reply) = call(&planes, aggregator(), LIST, json!({})).await;
        assert_eq!(ty, FrameType::Response);
        assert_eq!(
            reply,
            json!({"grants":[{
                "id":"site", "agent_id":"agent-alf", "module":"cerebellum", "card_ref":"card",
                "holder":{"kind":"agent","agent_id":"agent-alf"}, "scope":"site",
                "granted_at_ms":1_000_000, "expires_at_ms":END,
                "subject_label":format!("github.com: {access}"),
                "scope_label":format!("github.com without its subdomains, in the Fonso's own browser. It may submit {consent}. Ends early if Browser and Computer Use restarts."),
                "words":{
                    "subject_label":phrase("website_permission", json!({"site":"github.com","reach":"exact","access":access_word})),
                    "scope_label":{"join":"sentences", "of":[
                        phrase("site_without_subdomains_in_browser", json!({"site":"github.com","browser":"own"})),
                        phrase("may_submit_forms", json!({"forms":{"choices":choices,"total":choices.len()}})),
                        {"code":"ends_early_after_a_restart"},
                    ]},
                },
            }]}),
        );
    }
}

struct UnnamedApps;
impl crate::computer_capability::apps::TargetResolver for UnnamedApps {
    fn resolve(&self, bundle: &str) -> TargetResolution {
        if bundle == "com.example.Stopped" {
            TargetResolution::NotRunning
        } else {
            TargetResolution::Resolved(ProcessGrant {
                pid: 42,
                bundle_identity: bundle.into(),
                process_generation_evidence: "fixture".into(),
            })
        }
    }
}

#[tokio::test]
async fn provider_app_labels_use_display_names_or_the_stored_public_app_identity() {
    let (planes, _, _, _) = fixture(vec![row(
        "app",
        head("agent-alf"),
        GrantSubject::App("com.apple.TextEdit".into()),
        None,
        "card",
    )]);
    let (_, reply) = call(&planes, aggregator(), LIST, json!({})).await;
    assert_eq!(reply["grants"][0]["subject_label"], "TextEdit");
    assert_eq!(
        reply["grants"][0]["scope_label"],
        "The app com.apple.TextEdit"
    );

    for app in ["com.example.Stopped", "example-editor"] {
        let (mut planes, store, _, _) = fixture(vec![row(
            "app",
            head("agent-alf"),
            GrantSubject::App(app.into()),
            None,
            "card",
        )]);
        planes.management = Arc::new(
            management::ManagementPlane::new(Arc::new(UnnamedApps)).with_agent_grants(store),
        );
        let (_, reply) = call(&planes, aggregator(), LIST, json!({})).await;
        assert_eq!(
            reply,
            json!({"grants":[{
                "id":"app", "agent_id":"agent-alf", "module":"cerebellum", "card_ref":"card",
                "holder":{"kind":"agent","agent_id":"agent-alf"}, "scope":"app",
                "granted_at_ms":1_000_000, "subject_label":app, "scope_label":format!("The app {app}"),
                "words":{
                    "subject_label":"as_written",
                    "scope_label":phrase("app_by_identifier", json!({"app":app})),
                },
            }]})
        );
    }
}

#[test]
fn a_site_name_too_long_for_a_value_keeps_the_whole_row_in_english() {
    let site = format!("{}.test", "x".repeat(401));
    let grant = row(
        "site",
        head("agent-alf"),
        GrantSubject::Domain(site.clone()),
        None,
        "card",
    );
    assert_eq!(
        list_reply(vec![describe(&grant, &BTreeMap::new())], false),
        json!({"grants":[{
            "id":"site", "agent_id":"agent-alf", "module":"cerebellum", "card_ref":"card",
            "holder":{"kind":"agent","agent_id":"agent-alf"}, "scope":"site",
            "granted_at_ms":1_000_000, "subject_label":format!("{site} and its subdomains: Edit"),
            "scope_label":format!("{site} and its subdomains, in the Fonso's own browser. Only over HTTPS on the standard port (443)."),
        }]})
    );
}

#[test]
fn words_over_one_kibibyte_leave_only_that_row_in_english() {
    // Both names fit the value's character limit, but each row says the name twice.
    let site = format!("{}.test", "é".repeat(250));
    let grant = row(
        "site",
        head("agent-alf"),
        GrantSubject::Domain(site),
        None,
        "card",
    );
    let large = describe(&grant, &BTreeMap::new());
    let short = describe(
        &row(
            "computer",
            head("agent-alf"),
            GrantSubject::WholeComputer,
            None,
            "card",
        ),
        &BTreeMap::new(),
    );
    let mut english = large.clone();
    english.as_object_mut().unwrap().remove("words").unwrap();
    assert_eq!(
        list_reply(vec![large, short.clone()], false),
        json!({"grants": [short, english]}),
    );
}

#[test]
fn a_reply_over_one_mebibyte_leaves_all_rows_in_english() {
    let make = |id| {
        describe(
            &row(
                id,
                head("agent-alf"),
                GrantSubject::WholeComputer,
                None,
                "card",
            ),
            &BTreeMap::new(),
        )
    };
    let small = make("a");
    let base = make("b");
    // Count the reply envelope too, including the incomplete flag.
    let length = json!({"grants":[small, base], "incomplete":true})
        .to_string()
        .len();
    let at_limit = format!("b{}", "x".repeat(1024 * 1024 - length));
    let fits = make(&at_limit);
    assert_eq!(
        list_reply(vec![small.clone(), fits.clone()], true),
        json!({"grants":[small, fits], "incomplete":true})
    );

    let above_limit = make(&format!("{at_limit}x"));
    let english = |mut row: Value| {
        row.as_object_mut().unwrap().remove("words").unwrap();
        row
    };
    assert_eq!(
        list_reply(vec![above_limit.clone(), small.clone()], true),
        json!({
            "grants":[english(small), english(above_limit)], "incomplete":true,
        })
    );
}
