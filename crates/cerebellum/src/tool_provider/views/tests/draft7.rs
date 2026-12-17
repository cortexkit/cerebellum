use super::*;
use occipital_lang::{
    evaluate_template, CatalogVersion, CheckContext, HostProjection, HostValues, MarkdownKind,
    Profile, Severity, ToolInputs, TreeNode, TreeValue,
};
use occipital_registry::view::{check_view, input, row_heights, tool_catalog_digest, view};

const BROWSER_ROW: &str = include_str!("../../../../resources/tool-views/draft7/browser-row.ui");
const BROWSER_PAGE: &str = include_str!("../../../../resources/tool-views/draft7/browser-page.ui");
const COMPUTER_ROW: &str = include_str!("../../../../resources/tool-views/draft7/computer-row.ui");
const COMPUTER_PAGE: &str =
    include_str!("../../../../resources/tool-views/draft7/computer-page.ui");
const CATALOG_DIGEST: &str =
    "sha256:91c70fc8da7937f8c1acfa4d7b41c0ac4a716fde3a224d14124b65bcaaedc0e1";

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
    let input = json!({"action":"navigate","url":"https://demo:private-password@requested.example.test:8443/private-path?q=private-query#private-fragment"});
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
               "completion":{"outcome":"success","site":"https://signed-in.example.test"}}),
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
        json!({"input":{"action":"read_state","target":"Other App"},"record":success,"output":"private-screen-text"}),
        json!({"input":input,"record":record("held",Some("consent"))}),
        json!({"input":input,"record":record("error",Some("screen_locked"))}),
        json!({"input":input,"record":record("partial",Some("outcome_unknown"))}),
        json!({"input":input,"record":record("held",Some("consent")),
               "completion":{"outcome":"error","reason":"consent_expired"}}),
        json!({"input":{"action":"write_text","text":"private-typed-text","element_id":"element-1"},
               "record":{"plane":"computer","action":"write_text","outcome":"success","durationMs":55,"queuedMs":0}}),
    ]
}

fn samples(tool: &str) -> (&'static str, Vec<Value>) {
    match tool {
        flat_tools::BROWSER_USE => ("browser", browser_samples()),
        flat_tools::COMPUTER_USE => ("computer", computer_samples()),
        _ => panic!("no draft view samples for {tool}"),
    }
}

fn render(candidate: &ViewManifest, profile: Profile, sample: &Value) -> Vec<Value> {
    let is_page = profile == Profile::ToolPage;
    let slot = if is_page { "page" } else { "row" };
    let template = &candidate.template[slot];
    let tool = candidate.tool.as_ref().unwrap();
    let mut snapshot = json!({
        "call": {
            "phase": "answered", "startedAtMs": null, "finishedAtMs": null,
            "isError": null, "outputBytes": null, "unanswered": null,
        },
        "start": null,
        "record": sample["record"], "completion": sample["completion"],
    });
    if is_page {
        snapshot["output"] = sample["output"].clone();
        snapshot["detail"] = Value::Null;
        snapshot["live"] = Value::Null;
        snapshot["reads"] = Value::Null;
        snapshot["media"] = json!([]);
    }
    let mut context = CheckContext::new(profile);
    context.catalog = CatalogVersion::Tool1_1;
    context.execution_dialect = template["executionDialect"].as_str().unwrap().into();
    context.tool = Some(ToolInputs {
        input: HostProjection {
            value: sample["input"].clone(),
            schema: input(&tool.input_schema),
        },
        view: HostProjection {
            value: snapshot,
            schema: view(&candidate.record_schema, profile),
        },
        truncated: false,
        truncated_fields: vec![],
    });
    let evaluated = evaluate_template(
        template["source"].as_str().unwrap().as_bytes(),
        &context,
        &HostValues::default(),
    )
    .unwrap_or_else(|error| panic!("{} {slot}: {error:?}; sample: {sample}", tool.name));
    assert!(evaluated.abort.is_none(), "{evaluated:?}");
    assert!(
        evaluated
            .diagnostics
            .iter()
            .all(|d| d.severity() != Severity::Error),
        "{} {slot}: {:?}; sample: {sample}",
        tool.name,
        evaluated.diagnostics,
    );
    components(&evaluated.tree.unwrap().blocks)
}

fn components(nodes: &[TreeNode]) -> Vec<Value> {
    // The sample lists components, not the source's line breaks between them.
    nodes
        .iter()
        .filter(|node| {
            !matches!(node, TreeNode::Markdown { kind: MarkdownKind::SoftBreak, children } if children.is_empty())
        })
        .map(component)
        .collect()
}

fn component(node: &TreeNode) -> Value {
    let TreeNode::Component {
        name,
        props,
        children,
    } = node
    else {
        panic!("expected a component, got {node:?}");
    };
    let props = props
        .iter()
        .map(|(key, value)| {
            let value = match value {
                TreeValue::Null => Value::Null,
                TreeValue::String(text) => json!(text),
                TreeValue::Boolean(flag) => json!(flag),
                _ => panic!("unexpected {name:?}.{key:?}: {value:?}"),
            };
            (key.as_str().to_owned(), value)
        })
        .collect::<Map<_, _>>();
    json!({"name": name, "props": props, "children": components(children)})
}

#[test]
fn candidates_replace_only_templates_on_every_kept_pin() {
    let kept = published();
    let request = json!({"pins": kept.keys().collect::<Vec<_>>()});
    let served = answer(request.as_object().unwrap()).unwrap();
    for (pin, old) in kept {
        let next = candidate(old.clone());
        assert!(next.check_pin(pin).unwrap(), "{pin}");
        assert!(next.template_revision > old.template_revision, "{pin}");
        assert_eq!(next.record_schema, old.record_schema, "{pin}");
        assert_eq!(next.reads, old.reads, "{pin}");
        assert_eq!(next.tool, old.tool, "{pin}");
        assert_eq!(served["views"][pin], serde_json::to_value(old).unwrap());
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

#[test]
fn candidates_pass_the_registry_and_render_without_private_data() {
    assert_eq!(tool_catalog_digest(), CATALOG_DIGEST);
    for (pin, kept) in published() {
        let next = candidate(kept.clone());
        let tool = next.tool.as_ref().unwrap();
        let schema = &tool.input_schema;
        let reports = check_view(&next.template, &next.record_schema, schema).unwrap();
        assert_eq!(reports.len(), 2, "{pin}");
        for report in reports {
            assert!(report.passed(), "{pin}: {report:?}");
        }

        let (_, samples) = samples(&tool.name);
        let empty = json!({"input": samples[0]["input"]});
        let page = render(&next, Profile::ToolPage, &empty);
        assert_eq!(page.len(), 1, "{pin}: {page:?}");
        assert_eq!(page[0]["name"], "CardHeader", "{pin}");

        for sample in samples {
            let heights = row_heights(
                &next.template["row"],
                &next.record_schema,
                schema,
                &sample["input"],
                sample.get("record"),
                sample.get("completion"),
            )
            .unwrap_or_else(|error| panic!("{pin}: {error}; sample: {sample}"));
            for height in heights {
                assert_eq!(
                    height.waiting, height.filled,
                    "{pin}: width {}",
                    height.width
                );
            }
            let row = render(&next, Profile::ToolRow, &sample);
            let page = render(&next, Profile::ToolPage, &sample);
            assert_eq!(row.len(), 1, "{pin}: {row:?}");
            assert_eq!(row[0]["name"], "Slot", "{pin}");
            let header = &row[0]["children"][0];
            assert_eq!(header["name"], "ToolHeader", "{pin}: {row:?}");
            assert_eq!(page[0]["name"], "CardHeader", "{pin}");
            let rendered = json!([row, page]).to_string();
            assert!(!rendered.contains("private-"), "{pin}: {rendered}");
            if sample["record"].is_null() {
                assert_eq!(page.len(), 2, "{pin}: {page:?}");
                assert_eq!(page[1]["name"], "ToolText", "{pin}");
                assert_eq!(page[1]["props"]["text"], sample["output"], "{pin}");
                continue;
            }
            assert!(!rendered.contains("ToolText"), "{pin}: {rendered}");
            assert!(!rendered.contains("Picture"), "{pin}: {rendered}");
            let facts = facts(&page);
            if sample["record"]["plane"] == "browser" && !sample["record"]["site"].is_null() {
                let (host, origin) = if sample["completion"]["site"].is_null() {
                    ("example.test", "https://example.test:8443")
                } else {
                    ("signed-in.example.test", "https://signed-in.example.test")
                };
                assert_eq!(header["props"]["subtitle"], host, "{pin}");
                assert_eq!(facts["In"]["value"], host, "{pin}");
                assert_eq!(facts["In"]["detail"], origin, "{pin}");
            } else if sample["record"]["app"] == "com.apple.finder" {
                assert_eq!(header["props"]["subtitle"], "Finder", "{pin}");
                assert_eq!(facts["In"]["value"], "Finder", "{pin}");
                assert_eq!(facts["In"]["detail"], "com.apple.finder", "{pin}");
            }
            if sample["record"]["reason"] == "screen_locked" {
                assert_eq!(page[1]["name"], "Callout", "{pin}");
                assert_eq!(
                    page[1]["props"]["title"], "Refused: the screen is locked",
                    "{pin}"
                );
                assert_eq!(
                    facts["Ended"]["value"], "Refused before anything was sent",
                    "{pin}"
                );
                assert_eq!(facts["Ended"]["detail"], "screen_locked", "{pin}");
            }
        }
    }
}

fn facts(page: &[Value]) -> BTreeMap<&str, &Value> {
    page.iter().find(|node| node["name"] == "Facts").unwrap()["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|fact| {
            let props = &fact["props"];
            (props["label"].as_str().unwrap(), props)
        })
        .collect()
}

/// Write one checker document for each exact pin, including the historical
/// schemas. The document name is only an index; use its `pin` to tag samples.
#[test]
#[ignore = "explicit fixture generator"]
fn export_draft7_checker_inputs() {
    let output = std::env::var_os("CK_TOOL_VIEW_CHECK_OUTPUT").expect("set the output directory");
    let output = std::path::Path::new(&output);
    std::fs::create_dir_all(output).unwrap();
    for (index, (pin, kept)) in published().iter().enumerate() {
        let view = candidate(kept.clone());
        let tool = view.tool.as_ref().unwrap();
        let (plane, samples) = samples(&tool.name);
        let rendered = samples
            .iter()
            .map(|sample| {
                json!({
                    "sample": sample,
                    "row": render(&view, Profile::ToolRow, sample),
                    "page": render(&view, Profile::ToolPage, sample),
                })
            })
            .collect::<Vec<_>>();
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
        let rendered = json!({"pin": pin, "rendered": rendered});
        std::fs::write(
            output.join(format!("{plane}-{index}-rendered.json")),
            format!("{}\n", serde_json::to_string_pretty(&rendered).unwrap()),
        )
        .unwrap();
    }
}

fn export_view_answers(
    output: &std::path::Path,
    status: &str,
    views: &BTreeMap<String, ViewManifest>,
) {
    for (pin, view) in views {
        let parsed = VersionedSchemaPin::parse(pin).unwrap();
        let catalog = view.template["row"]["catalog"]["digest"]
            .as_str()
            .unwrap()
            .strip_prefix("sha256:")
            .unwrap();
        assert_eq!(
            view.template["page"]["catalog"]["digest"],
            format!("sha256:{catalog}")
        );
        let arguments = json!({"pins":[pin]});
        let answer = answer_with_views(arguments.as_object().unwrap(), views).unwrap();
        let bytes = serde_json::to_vec(&answer).unwrap();
        let reply: ViewsReply = serde_json::from_slice(&bytes).unwrap();
        reply
            .validate_for(&ViewsRequest::new(vec![pin.clone()]))
            .unwrap();
        let prefix = format!(
            "tool-views_{status}_catalog-{}_template-revision-{}",
            &catalog[..8],
            view.template_revision,
        );
        let filename = match parsed {
            VersionedSchemaPin::Tp1(pin) => format!(
                "{prefix}_{}_{}_semantics-{}.json",
                pin.tool, pin.schema_digest, pin.semantics
            ),
            VersionedSchemaPin::Tp2(pin) => format!(
                "{prefix}_{}_{}_major-{}.json",
                pin.tool, pin.schema_digest, pin.major
            ),
            _ => panic!("unsupported published pin scheme"),
        };
        std::fs::write(output.join(filename), bytes).unwrap();
    }
}

#[test]
fn export_keeps_legacy_names_and_writes_separate_major_tagged_views() {
    let output = std::env::temp_dir().join(format!(
        "cerebellum-tool-view-export-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&output).unwrap();
    let views = published();
    export_view_answers(&output, "currently-served", views);
    let files = std::fs::read_dir(&output)
        .unwrap()
        .map(|file| {
            let file = file.unwrap();
            (file.file_name(), std::fs::read(file.path()).unwrap())
        })
        .collect::<BTreeMap<_, _>>();
    std::fs::remove_dir_all(&output).unwrap();

    assert_eq!(files.len(), 11, "each exported pin must have its own file");
    for (pin, view) in views {
        let parsed = VersionedSchemaPin::parse(pin).unwrap();
        let (digest, suffix) = match &parsed {
            VersionedSchemaPin::Tp1(pin) => (&pin.schema_digest, "semantics-1"),
            VersionedSchemaPin::Tp2(pin) => (&pin.schema_digest, "major-1"),
            _ => panic!("unsupported published pin scheme"),
        };
        let filename = format!(
            "tool-views_currently-served_catalog-fca1248f_template-revision-{}_{}_{}_{suffix}.json",
            view.template_revision,
            parsed.tool(),
            digest
        );
        let reply: ViewsReply =
            serde_json::from_slice(&files[std::ffi::OsStr::new(&filename)]).unwrap();
        reply
            .validate_for(&ViewsRequest::new(vec![pin.clone()]))
            .unwrap();
        let ViewEntry::Manifest(exported) = &reply.views[pin] else {
            panic!("{pin} was not exported as a view");
        };
        assert_eq!(exported, view, "{pin}");
    }
}

/// Capture the exact single-pin response bodies through the production reply
/// handler. The candidate publication set is local to this explicit generator;
/// normal `tool.views` requests continue to use the currently served set.
#[test]
#[ignore = "explicit phone-reader sample generator"]
fn export_phone_reader_provider_views() {
    let output = std::env::var_os("CK_PHONE_READER_VIEW_OUTPUT")
        .map(std::path::PathBuf::from)
        .expect("set CK_PHONE_READER_VIEW_OUTPUT to an empty capture directory");
    std::fs::create_dir_all(&output).unwrap();
    let current = published();
    let primary = current
        .iter()
        .map(|(pin, kept)| (pin.clone(), candidate(kept.clone())))
        .collect::<BTreeMap<_, _>>();
    for view in primary.values() {
        assert_eq!(view.template_revision, 10);
        assert_eq!(view.template["row"]["catalog"]["digest"], CATALOG_DIGEST);
    }
    export_view_answers(&output, "primary", &primary);
    export_view_answers(&output, "currently-served", current);
}
