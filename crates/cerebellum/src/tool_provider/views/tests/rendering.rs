use super::*;
use occipital_lang::{
    evaluate_template, CatalogVersion, CheckContext, HostProjection, HostValues, MarkdownKind,
    Profile, Severity, ToolInputs, TreeNode, TreeValue,
};
use occipital_registry::view::{check_view, input, row_heights, tool_catalog_digest, view};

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
        json!({"input":input,"completion":{"outcome":"error","reason":"consent_declined"},
               "output":"private-page-text"}),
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
        json!({"input":input,"completion":{"outcome":"error","reason":"consent_expired"},
               "output":"private-screen-text"}),
        json!({"input":{"action":"write_text","text":"private-typed-text","element_id":"element-1"},
               "record":{"plane":"computer","action":"write_text","outcome":"success","durationMs":55,"queuedMs":0}}),
    ]
}

fn samples(tool: &str) -> (&'static str, Vec<Value>) {
    match tool {
        flat_tools::BROWSER_USE => ("browser", browser_samples()),
        flat_tools::COMPUTER_USE => ("computer", computer_samples()),
        _ => panic!("no view samples for {tool}"),
    }
}

fn render(manifest: &ViewManifest, profile: Profile, sample: &Value) -> Vec<Value> {
    let is_page = profile == Profile::ToolPage;
    let slot = if is_page { "page" } else { "row" };
    let template = &manifest.template[slot];
    let tool = manifest.tool.as_ref().unwrap();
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
            schema: view(&manifest.record_schema, profile),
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
fn served_views_pass_the_registry_and_render_without_private_data() {
    assert_eq!(tool_catalog_digest(), TOOL_CATALOG_DIGEST);
    for (pin, manifest) in published() {
        let tool = manifest.tool.as_ref().unwrap();
        let schema = &tool.input_schema;
        let reports = check_view(&manifest.template, &manifest.record_schema, schema).unwrap();
        assert_eq!(reports.len(), 2, "{pin}");
        for report in reports {
            assert!(report.passed(), "{pin}: {report:?}");
        }

        if tool.name == flat_tools::BROWSER_USE && schema["properties"].get("key").is_some() {
            let sample = json!({"input":{"action":"press_key","key":"enter"}});
            let row = render(manifest, Profile::ToolRow, &sample);
            assert_eq!(
                row[0]["children"][0]["props"]["title"], "Press key: enter",
                "{pin}"
            );
        }

        let (_, samples) = samples(&tool.name);
        let empty = json!({"input": samples[0]["input"]});
        let page = render(manifest, Profile::ToolPage, &empty);
        assert_eq!(page.len(), 1, "{pin}: {page:?}");
        assert_eq!(page[0]["name"], "CardHeader", "{pin}");

        for sample in samples {
            let heights = row_heights(
                &manifest.template["row"],
                &manifest.record_schema,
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
            let row = render(manifest, Profile::ToolRow, &sample);
            let page = render(manifest, Profile::ToolPage, &sample);
            assert_eq!(row.len(), 1, "{pin}: {row:?}");
            assert_eq!(row[0]["name"], "Slot", "{pin}");
            let header = &row[0]["children"][0];
            assert_eq!(header["name"], "ToolHeader", "{pin}: {row:?}");
            assert_eq!(page[0]["name"], "CardHeader", "{pin}");
            let rendered = json!([row, page]).to_string();
            assert!(!rendered.contains("private-"), "{pin}: {rendered}");
            if sample["record"].is_null() && sample["completion"].is_null() {
                assert_eq!(page.len(), 2, "{pin}: {page:?}");
                assert_eq!(page[1]["name"], "ToolText", "{pin}");
                assert_eq!(page[1]["props"]["text"], sample["output"], "{pin}");
                continue;
            }
            assert!(!rendered.contains("ToolText"), "{pin}: {rendered}");
            assert!(!rendered.contains("Picture"), "{pin}: {rendered}");
            let hint = page.iter().find(|node| node["name"] == "Hint").unwrap();
            let text = hint["props"]["text"].as_str().unwrap();
            assert!(
                text.ends_with("Open Raw to see what the Fonso received."),
                "{pin}: {text}"
            );
            assert!(!text.contains("Alfonso"), "{pin}: {text}");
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
fn export_published_checker_inputs() {
    let output = std::env::var_os("CK_TOOL_VIEW_CHECK_OUTPUT").expect("set the output directory");
    let output = std::path::Path::new(&output);
    std::fs::create_dir_all(output).unwrap();
    for (index, (pin, view)) in published().iter().enumerate() {
        let tool = view.tool.as_ref().unwrap();
        let (plane, samples) = samples(&tool.name);
        let rendered = samples
            .iter()
            .map(|sample| {
                json!({
                    "sample": sample,
                    "row": render(view, Profile::ToolRow, sample),
                    "page": render(view, Profile::ToolPage, sample),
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
        let answer = answer(arguments.as_object().unwrap()).unwrap();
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

    assert_eq!(files.len(), 13, "each exported pin must have its own file");
    for (pin, view) in views {
        let parsed = VersionedSchemaPin::parse(pin).unwrap();
        let (digest, suffix) = match &parsed {
            VersionedSchemaPin::Tp1(pin) => (&pin.schema_digest, "semantics-1"),
            VersionedSchemaPin::Tp2(pin) => (&pin.schema_digest, "major-1"),
            _ => panic!("unsupported published pin scheme"),
        };
        let filename = format!(
            "tool-views_currently-served_catalog-91c70fc8_template-revision-{}_{}_{}_{suffix}.json",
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
