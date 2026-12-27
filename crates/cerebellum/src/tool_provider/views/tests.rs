use super::*;

mod rendering;

use cortexkit_role_tool_provider::catalog::structural_schema;
use std::collections::BTreeSet;

// The catalog advertises ability_use before an Occipital view is published for it.
const TOOLS_WITHOUT_PUBLISHED_VIEWS: &[&str] = &[flat_tools::ABILITY_USE];

fn current_definitions() -> Vec<CatalogTool> {
    let browser = browser_tools()
        .into_iter()
        .map(|tool| tool.name)
        .collect::<Vec<_>>();
    definitions(&browser, &computer_names(false, false))
}

fn computer_names(click: bool, drag: bool) -> Vec<String> {
    cerebellum_computer::capability::ComputerCapability::ALL
        .into_iter()
        .map(|capability| capability.capability_id().to_string())
        .filter(|name| crate::computer_capability::servable(name).is_some())
        .filter(|name| click || name != "computer.takeover_click")
        .filter(|name| drag || name != "computer.takeover_drag")
        .collect()
}

fn current_definitions_requiring_views() -> impl Iterator<Item = CatalogTool> {
    current_definitions()
        .into_iter()
        .filter(|tool| !TOOLS_WITHOUT_PUBLISHED_VIEWS.contains(&tool.name.as_str()))
}

fn pin(tool: &CatalogTool) -> String {
    SchemaPin::new(&tool.name, &tool.schema_digest, tool.semantics)
        .encode()
        .unwrap()
}

#[test]
fn published_pins_schemas_and_reads_are_kept_byte_for_byte() {
    // This release's table is append-only. A future release keeps this file and
    // its digest, and adds another table for newly published pins.
    assert_eq!(
        manifest::sha256_hex(PUBLISHED.as_bytes()),
        "24c1c1a38f0cdf5dfcddc6346d2cd544d60bfa7df311f53f42fede9bafdbb7e0"
    );
    let kept: BTreeMap<String, Value> = serde_json::from_str(PUBLISHED).unwrap();
    let served = published();
    for (pin, entry) in kept {
        let view = &served[&pin];
        assert_eq!(
            serde_json::to_vec(&serde_json::to_value(&view.record_schema).unwrap()).unwrap(),
            serde_json::to_vec(&entry["record_schema"]).unwrap()
        );
        assert_eq!(
            serde_json::to_vec(&view.reads).unwrap(),
            serde_json::to_vec(&entry["reads"]).unwrap()
        );
    }
    for tool in current_definitions_requiring_views() {
        assert_eq!(served[&pin(&tool)].record_schema, tool_display::schema());
    }
}

#[test]
fn pointer_fronting_publication_is_a_separately_frozen_addition() {
    assert_eq!(
        manifest::sha256_hex(POINTER_FRONTING_PUBLISHED.as_bytes()),
        "c4a12dab86d1ceebe50aa5f3b8b22c3536fb318d4aec51779673865ab5ca719f"
    );
    let addition: BTreeMap<String, Value> =
        serde_json::from_str(POINTER_FRONTING_PUBLISHED).unwrap();
    assert_eq!(addition.len(), 1);
    let legacy: BTreeMap<String, Value> = serde_json::from_str(PUBLISHED).unwrap();
    let served = published();
    for (pin, entry) in addition {
        assert!(!legacy.contains_key(&pin));
        assert_eq!(entry["tool"]["name"], "computer_use");
        assert_eq!(
            serde_json::to_value(&served[&pin].record_schema).unwrap(),
            entry["record_schema"]
        );
    }
}

#[test]
fn move_scroll_only_publication_keeps_both_historical_tables() {
    assert_eq!(
        manifest::sha256_hex(POINTER_MOVE_SCROLL_PUBLISHED.as_bytes()),
        "ae2dde192735556ff3e8f95349aeeb17f840ed8750d198ea857d578d32c718f0"
    );
    let addition: BTreeMap<String, Value> =
        serde_json::from_str(POINTER_MOVE_SCROLL_PUBLISHED).unwrap();
    assert_eq!(addition.len(), 1);
    let served = published();
    for (pin, entry) in addition {
        assert!(served.contains_key(&pin));
        let bytes = entry.to_string();
        assert!(!bytes.contains("takeover_click"));
        assert!(!bytes.contains("takeover_drag"));
    }
}

#[test]
fn every_published_pin_recomputes_from_its_stored_tool() {
    // The display server rebuilds a pin from the view's `tool`, so a stored
    // definition that no longer hashes to its key would turn a working row into
    // an unknown view.
    let mut kept: BTreeMap<String, Value> = serde_json::from_str(PUBLISHED).unwrap();
    kept.extend(
        serde_json::from_str::<BTreeMap<String, Value>>(POINTER_FRONTING_PUBLISHED).unwrap(),
    );
    kept.extend(
        serde_json::from_str::<BTreeMap<String, Value>>(POINTER_MOVE_SCROLL_PUBLISHED).unwrap(),
    );
    kept.extend(
        serde_json::from_str::<BTreeMap<String, Value>>(BROWSER_FILTERED_WAIT_PUBLISHED).unwrap(),
    );
    kept.extend(serde_json::from_str::<BTreeMap<String, Value>>(BROWSER_KEYS_PUBLISHED).unwrap());
    kept.extend(
        serde_json::from_str::<BTreeMap<String, Value>>(BROWSER_REGIONS_PUBLISHED).unwrap(),
    );
    kept.extend(serde_json::from_str::<BTreeMap<String, Value>>(LINUX_DESKTOP_PUBLISHED).unwrap());
    kept.extend(
        serde_json::from_str::<BTreeMap<String, Value>>(BROWSER_RELEASE_PUBLISHED).unwrap(),
    );
    for (pin, entry) in &kept {
        let tool: ViewTool = serde_json::from_value(entry["tool"].clone()).unwrap();
        assert_eq!(tool.name, SchemaPin::parse(pin).unwrap().tool, "{pin}");
        assert_eq!(
            tool.semantics,
            SchemaPin::parse(pin).unwrap().semantics,
            "{pin}"
        );
        assert_eq!(
            cortexkit_role_tool_provider::catalog::schema_digest(
                &cortexkit_role_tool_provider::catalog::structural_schema(&tool.input_schema)
            )
            .unwrap(),
            SchemaPin::parse(pin).unwrap().schema_digest,
            "{pin}"
        );
        let view = &published()[pin];
        assert!(view.check_pin(pin).unwrap(), "{pin}");
    }
    // Every current definition that requires a view still has a published pin.
    for tool in current_definitions_requiring_views() {
        assert!(kept.contains_key(&pin(&tool)));
    }
}

#[test]
fn shipped_legacy_call_pins_match_the_pre_versioning_views_only() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/tool-views");
    let mut on_disk = BTreeSet::new();
    for file in std::fs::read_dir(dir).unwrap() {
        let path = file.unwrap().path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let table: BTreeMap<String, Value> =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for pin in table.into_keys() {
            if matches!(
                VersionedSchemaPin::parse(&pin),
                Ok(VersionedSchemaPin::Tp1(_))
            ) {
                assert!(on_disk.insert(pin), "duplicate identity in {path:?}");
            }
        }
    }
    let shipped: BTreeSet<_> = shipped_legacy_pins()
        .iter()
        .map(|pin| pin.encode().unwrap())
        .collect();
    let published_legacy: BTreeSet<_> = published()
        .keys()
        .filter(|pin| {
            matches!(
                VersionedSchemaPin::parse(pin),
                Ok(VersionedSchemaPin::Tp1(_))
            )
        })
        .cloned()
        .collect();
    assert_eq!(shipped.len(), 7);
    // The Linux desktop had no callable catalog entry before versioning. Its
    // view must not make this legacy pin valid for a different action set.
    let linux_pin =
        "tp1:computer_use:cc555e755e3d90bb6374d365b15cdf8709814c0d294a1b6dd523bb85cc266ab4:1";
    let mut expected = shipped;
    assert!(expected.insert(linux_pin.into()));
    let browser = current_definitions_requiring_views()
        .find(|tool| tool.name == flat_tools::BROWSER_USE)
        .unwrap();
    let current = pin(&browser);
    assert!(!shipped_legacy_pins()
        .iter()
        .any(|pin| pin.encode().unwrap() == current));
    assert!(expected.insert(current));
    assert_eq!(on_disk, expected);
    assert_eq!(published_legacy, expected);
    let other = current_definitions()
        .into_iter()
        .find(|tool| tool.name == flat_tools::COMPUTER_USE)
        .unwrap();
    let refused = super::super::check_admitted_pin(
        &other,
        &VersionedSchemaPin::parse(linux_pin).unwrap(),
        Some(&serde_json::json!({"action":"list_apps"})),
    )
    .unwrap_err();
    assert_eq!(refused.code, errors::TOOL_SCHEMA_CHANGED);
}

#[test]
fn versioned_views_match_each_supported_flat_schema_and_reuse_its_kept_reply() {
    let browser = browser_tools()
        .into_iter()
        .map(|tool| tool.name)
        .collect::<Vec<_>>();
    let cases = [
        (BROWSER_RELEASE_PUBLISHED, Vec::new()),
        (PUBLISHED, computer_names(false, true)),
        (POINTER_FRONTING_PUBLISHED, computer_names(true, true)),
        (POINTER_MOVE_SCROLL_PUBLISHED, computer_names(false, false)),
        (
            LINUX_DESKTOP_PUBLISHED,
            computer_names(true, true)
                .into_iter()
                .filter(|name| name != "computer.press_point")
                .collect(),
        ),
    ];
    let historical: BTreeMap<String, Value> =
        serde_json::from_str(BROWSER_REGIONS_PUBLISHED).unwrap();
    let (old_pin, old_entry) = historical.iter().next().unwrap();
    assert_eq!(historical.len(), 1);
    let old_schema = old_entry["tool"]["input_schema"].clone();
    assert!(!old_schema["properties"]["action"]["enum"]
        .as_array()
        .unwrap()
        .contains(&json!("release_tab")));
    assert_eq!(old_schema["properties"]["max_bytes"]["default"], 5000);
    let old_versioned =
        ViewTool::new_versioned("browser_use", old_schema.clone(), INITIAL_TOOL_VERSION);
    let old_versioned_pin = old_versioned.schema_pin().unwrap();
    assert_eq!(
        ViewTool::new_versioned("browser_use", old_schema, ToolVersion::new(1, 4, 0))
            .schema_pin()
            .unwrap(),
        old_versioned_pin
    );
    let request = ViewsRequest::new(vec![old_pin.clone(), old_versioned_pin.clone()]);
    let reply: ViewsReply =
        serde_json::from_value(answer(json!({"pins":request.pins}).as_object().unwrap()).unwrap())
            .unwrap();
    reply.validate_for(&request).unwrap();
    let ViewEntry::Manifest(old) = &reply.views[old_pin] else {
        panic!("missing historical browser view");
    };
    assert_eq!(serde_json::to_value(&old.tool).unwrap(), old_entry["tool"]);
    assert_eq!(
        serde_json::to_value(&reply.views[&old_versioned_pin]).unwrap(),
        serde_json::to_value(ViewEntry::Manifest(old.clone().with_tool(old_versioned))).unwrap()
    );
    let mut expected = BTreeSet::from([old_versioned_pin]);
    for (table, computer) in cases {
        let live = if computer.is_empty() {
            flat_tools::browser_tool(&browser)
        } else {
            flat_tools::computer_tool(&computer)
        }
        .unwrap();
        let catalog = definitions(&browser, &computer)
            .into_iter()
            .find(|tool| tool.name == live.name)
            .unwrap();
        let version = if computer.is_empty() {
            ToolVersion::new(1, 6, 0)
        } else {
            ToolVersion::new(1, 0, 0)
        };
        assert_eq!(catalog.version, Some(version));
        assert_eq!(catalog.semantics, 1);
        assert_eq!(catalog.description, live.description);
        assert_eq!(
            serde_json::to_vec(&catalog.input_schema).unwrap(),
            serde_json::to_vec(&live.schema).unwrap()
        );
        let kept: BTreeMap<String, Value> = serde_json::from_str(table).unwrap();
        let live_schema = structural_schema(&live.schema);
        if computer.is_empty() {
            let actions = live_schema["properties"]["action"]["enum"]
                .as_array()
                .unwrap();
            assert!(actions
                .windows(2)
                .any(|pair| pair == [json!("claim_tab"), json!("release_tab")]));
            assert_eq!(
                live_schema["properties"]["tab"],
                json!({"type":"string","minLength":1})
            );
            assert_eq!(
                live_schema["properties"]["max_bytes"],
                json!({"type":"integer","minimum":1,"maximum":262144})
            );
        }
        let digest = schema_digest(&live.schema).unwrap();
        let legacy = SchemaPin::new(&live.name, &digest, 1).encode().unwrap();
        assert_eq!(
            live_schema, kept[&legacy]["tool"]["input_schema"],
            "{legacy}"
        );

        let pin = ViewTool::new_versioned(&live.name, live.schema, INITIAL_TOOL_VERSION)
            .schema_pin()
            .unwrap();
        assert_eq!(catalog.schema_pin().encode().unwrap(), pin);
        let VersionedSchemaPin::Tp2(parsed) = VersionedSchemaPin::parse(&pin).unwrap() else {
            panic!("expected a major-version pin");
        };
        assert_eq!(parsed.schema_digest, digest);
        assert_eq!(parsed.major, 1);
        assert!(expected.insert(pin.clone()));

        let request = ViewsRequest::new(vec![legacy.clone(), pin.clone()]);
        let arguments = serde_json::to_value(&request).unwrap();
        let reply: ViewsReply =
            serde_json::from_value(answer(arguments.as_object().unwrap()).unwrap()).unwrap();
        reply.validate_for(&request).unwrap();
        let ViewEntry::Manifest(kept_view) = &reply.views[&legacy] else {
            panic!("missing legacy view for {legacy}");
        };
        let versioned = kept_view.clone().with_tool(ViewTool::new_versioned(
            &live.name,
            live_schema,
            INITIAL_TOOL_VERSION,
        ));
        assert_eq!(
            serde_json::to_vec(&reply.views[&pin]).unwrap(),
            serde_json::to_vec(&ViewEntry::Manifest(versioned)).unwrap()
        );
    }
    let actual = published()
        .keys()
        .filter(|pin| {
            matches!(
                VersionedSchemaPin::parse(pin).unwrap(),
                VersionedSchemaPin::Tp2(_)
            )
        })
        .cloned()
        .collect::<BTreeSet<_>>();
    assert_eq!(actual, expected);
}

/// The chat shows a call on Windows only if the definition there has a view.
#[test]
fn the_computer_actions_that_windows_serves_have_a_view() {
    use crate::windows_desktop::{
        ELEMENT_ROWS, KEYBOARD_ROWS, LAUNCH_ROW, POINTER_ROWS, STATE_ROWS,
    };
    let names: Vec<_> = STATE_ROWS
        .into_iter()
        .chain(ELEMENT_ROWS)
        .chain(KEYBOARD_ROWS)
        .chain(POINTER_ROWS)
        .chain([LAUNCH_ROW, "computer.wait"])
        .map(str::to_owned)
        .collect();
    let tool = flat_tools::computer_tool_on(&names, flat_tools::System::Windows).unwrap();
    let digest = schema_digest(&tool.schema).unwrap();
    let pin = SchemaPin::new(&tool.name, &digest, 1).encode().unwrap();
    assert!(published().contains_key(&pin), "{pin}");
    let versioned = ViewTool::new_versioned(&tool.name, tool.schema, INITIAL_TOOL_VERSION);
    assert!(published().contains_key(&versioned.schema_pin().unwrap()));
}

#[test]
fn filtered_browser_wait_publication_keeps_historical_pins() {
    assert_eq!(
        manifest::sha256_hex(BROWSER_FILTERED_WAIT_PUBLISHED.as_bytes()),
        "c0c11d94cb48675a9a41976f96900880f0bdaafb2f797f88bdab9f8a37203468"
    );
    let addition: BTreeMap<String, Value> =
        serde_json::from_str(BROWSER_FILTERED_WAIT_PUBLISHED).unwrap();
    assert_eq!(addition.len(), 1);
    let served = published();
    for (pin, entry) in addition {
        assert_eq!(entry["tool"]["name"], "browser_use");
        assert!(served[&pin].check_pin(&pin).unwrap());
        assert!(entry["tool"]["input_schema"]["properties"]
            .get("wait_for_ms")
            .is_some());
    }
}

#[test]
fn browser_key_view_keeps_the_previous_pin_and_only_key_aware_rows_use_the_key() {
    assert_eq!(
        manifest::sha256_hex(BROWSER_KEYS_PUBLISHED.as_bytes()),
        "d831d2472cb2fda35969506a676d51827f460700dd06e8f5b24d2a36090ca480"
    );
    let existing: BTreeMap<String, Value> =
        serde_json::from_str(BROWSER_FILTERED_WAIT_PUBLISHED).unwrap();
    let mut added: BTreeMap<String, Value> = serde_json::from_str(BROWSER_KEYS_PUBLISHED).unwrap();
    let (pin, _) = added.pop_first().expect("published key view");
    assert!(added.is_empty());
    let served = published();
    for old in existing.keys() {
        let view = &served[old];
        assert_eq!(view.template["row"]["source"], BROWSER_ROW);
    }
    let view = &served[&pin];
    assert!(view.template["row"]["source"]
        .as_str()
        .unwrap()
        .contains("input.key"));
    assert!(view.check_pin(&pin).unwrap());
}

#[test]
fn retained_views_use_the_new_catalog_at_the_next_revision() {
    let pins = published().keys().cloned().collect::<Vec<_>>();
    let request = ViewsRequest::new(pins);
    let args = json!({"pins": request.pins});
    let reply: ViewsReply =
        serde_json::from_value(answer(args.as_object().unwrap()).unwrap()).unwrap();
    reply.validate_for(&request).unwrap();
    for table in [
        PUBLISHED,
        POINTER_FRONTING_PUBLISHED,
        POINTER_MOVE_SCROLL_PUBLISHED,
        BROWSER_FILTERED_WAIT_PUBLISHED,
        BROWSER_KEYS_PUBLISHED,
        BROWSER_REGIONS_PUBLISHED,
        LINUX_DESKTOP_PUBLISHED,
        BROWSER_RELEASE_PUBLISHED,
    ] {
        let kept: BTreeMap<String, Value> = serde_json::from_str(table).unwrap();
        for (pin, entry) in kept {
            let ViewEntry::Manifest(view) = &reply.views[&pin] else {
                panic!("retained pin has no view: {pin}");
            };
            assert!(view.check_pin(&pin).unwrap(), "{pin}");
            assert_eq!(view.template_revision, 13, "{pin}");
            let served = serde_json::to_value(view).unwrap();
            for field in ["record_schema", "reads", "tool"] {
                assert_eq!(served[field], entry[field], "{pin} {field}");
            }
            for profile in ["row", "page"] {
                assert_eq!(
                    view.template[profile]["catalog"]["digest"], TOOL_CATALOG_DIGEST,
                    "{pin} {profile}"
                );
            }
        }
    }
}

#[test]
fn a_pin_outside_the_current_catalog_is_still_served_with_its_tool() {
    // A fixture table whose single pin no longer appears in the live catalog,
    // the situation a browser_use or computer_use definition change creates.
    let tool = ViewTool::new(
        flat_tools::BROWSER_USE,
        json!({"type":"object","properties":{"action":{"type":"string","enum":["retired_action"]}}}),
        1,
    );
    let pin = tool.schema_pin().unwrap();
    assert!(current_definitions()
        .iter()
        .all(|current| self::pin(current) != pin));
    let table = json!({
        pin.clone(): {
            "record_schema": tool_display::schema(),
            "reads": [],
            "tool": tool,
        }
    });
    let table: BTreeMap<String, Value> = serde_json::from_value(table).unwrap();
    let (kept_pin, entry) = table.iter().next().unwrap();
    let view = view(kept_pin, entry);
    assert!(view.check_pin(&pin).unwrap());
    assert_eq!(view.tool.as_ref().unwrap(), &tool);
    let reply = ViewsReply::new(
        [(pin.clone(), ViewEntry::Manifest(view))]
            .into_iter()
            .collect(),
    );
    let request = ViewsRequest::new(vec![pin.clone()]);
    reply.validate_for(&request).unwrap();
    let served: Value = serde_json::to_value(&reply).unwrap();
    assert_eq!(
        served["views"][&pin]["tool"]["name"],
        flat_tools::BROWSER_USE
    );
    assert_eq!(
        served["views"][&pin]["tool"]["input_schema"],
        json!({"type":"object","properties":{"action":{"type":"string","enum":["retired_action"]}}})
    );
}

#[test]
fn provider_view_tool_vectors_agree_with_what_views_serve() {
    // The provider crate's shared vectors state when a view's `tool` matches its
    // pin, and what an encoded view's bytes are. Cerebellum serves the matching
    // shape, so the same checks must hold for every published view.
    let vectors: Value =
        serde_json::from_str(cortexkit_role_tool_provider::vectors::VIEW_TOOLS_JSON).unwrap();
    for case in vectors["cases"].as_array().unwrap() {
        let view: ViewManifest = serde_json::from_value(case["view"].clone()).unwrap();
        let pin = case["pin"].as_str().unwrap();
        match case["check"].as_str().unwrap() {
            "present" => {
                assert!(view.check_pin(pin).unwrap(), "{}", case["name"]);
                assert_eq!(view.tool.as_ref().unwrap().schema_pin().unwrap(), pin);
            }
            "mismatch" => {
                assert!(view.check_pin(pin).is_err(), "{}", case["name"]);
                let computed = view.tool.as_ref().unwrap().schema_pin().unwrap();
                assert_eq!(computed, case["computed_pin"].as_str().unwrap());
            }
            "absent" => {
                assert!(!view.check_pin(pin).unwrap(), "{}", case["name"]);
                assert_eq!(
                    serde_json::to_string(&view).unwrap(),
                    case["encoded"].as_str().unwrap(),
                    "a legacy view keeps its bytes"
                );
            }
            other => panic!("unexpected check {other}"),
        }
    }
    let served = published();
    for (pin, entry) in served {
        assert!(entry.check_pin(pin).unwrap());
    }
}

#[test]
fn views_embed_exact_template_bytes_and_checked_inputs() {
    let served = published();
    for tool in current_definitions_requiring_views() {
        let check = match tool.name.as_str() {
            flat_tools::BROWSER_USE => {
                include_str!("../../../resources/tool-views/browser-check.json")
            }
            flat_tools::COMPUTER_USE => {
                include_str!("../../../resources/tool-views/computer-check.json")
            }
            _ => unreachable!(),
        };
        let templates = tool_templates(&tool.name, &tool.input_schema);
        let row = templates["row"]["source"].as_str().unwrap();
        let page = templates["page"]["source"].as_str().unwrap();
        let view = &served[&pin(&tool)];
        assert_eq!(
            view.template["row"]["source"].as_str().unwrap().as_bytes(),
            row.as_bytes()
        );
        assert_eq!(
            view.template["page"]["source"].as_str().unwrap().as_bytes(),
            page.as_bytes()
        );
        assert_eq!(view.template_revision, TEMPLATE_REVISION);
        let check: Value = serde_json::from_str(check).unwrap();
        // Windows words some field descriptions differently. Its schema has the
        // same structure, which the comparisons with `kept` and the digest prove.
        if !(cfg!(windows) && tool.name == flat_tools::COMPUTER_USE) {
            assert_eq!(check["input_schema"], tool.input_schema);
        }
        // The published view carries the shipped definition behind its pin,
        // stored rather than rebuilt. A pin covers the schema's structure, so
        // the stored copy is the shipped schema with description text removed.
        let kept = view.tool.as_ref().expect("published view carries its tool");
        assert_eq!(kept.name, tool.name);
        assert_eq!(kept.semantics, tool.semantics);
        assert_eq!(
            cortexkit_role_tool_provider::catalog::structural_schema(&check["input_schema"]),
            kept.input_schema
        );
        assert_eq!(
            cortexkit_role_tool_provider::catalog::schema_digest(&check["input_schema"]).unwrap(),
            tool.schema_digest
        );
        assert_eq!(check["view"], serde_json::to_value(view).unwrap());
        assert!(!row.contains("input.text"));
        assert!(!row.contains("input.secret"));
        assert!(!page.contains("input.secret"));
    }
}

#[test]
fn catalog_tools_without_published_views_resolve_to_unknown() {
    let tools = current_definitions();
    for &name in TOOLS_WITHOUT_PUBLISHED_VIEWS {
        let tool = tools
            .iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("{name} is missing from the catalog"));
        let legacy = pin(tool);
        assert_eq!(
            legacy,
            "tp1:ability_use:e6a408382d79f8b1bba8b6afeb45bb4682a90d31df31a21d1daf26b7d3555220:1"
        );
        let versioned =
            ViewTool::new_versioned(name, tool.input_schema.clone(), INITIAL_TOOL_VERSION)
                .schema_pin()
                .unwrap();
        assert_unknown_views(vec![legacy, versioned]);
    }
}

#[test]
fn wait_only_and_historical_only_schemas_do_not_gain_versioned_views() {
    let release: BTreeMap<String, Value> = serde_json::from_str(BROWSER_RELEASE_PUBLISHED).unwrap();
    let wait = flat_tools::computer_tool(&["computer.wait".into()]).unwrap();
    let mut pins = vec![
        ViewTool::new_versioned(wait.name, wait.schema, INITIAL_TOOL_VERSION)
            .schema_pin()
            .unwrap(),
    ];
    for (pin, view) in published() {
        let VersionedSchemaPin::Tp1(_) = VersionedSchemaPin::parse(pin).unwrap() else {
            continue;
        };
        if !VERSIONED_VIEW_SOURCES.contains(&pin.as_str()) && !release.contains_key(pin) {
            let tool = view.tool.as_ref().unwrap();
            pins.push(
                ViewTool::new_versioned(
                    &tool.name,
                    tool.input_schema.clone(),
                    INITIAL_TOOL_VERSION,
                )
                .schema_pin()
                .unwrap(),
            );
        }
    }
    assert_unknown_views(pins);
}

fn assert_unknown_views(pins: Vec<String>) {
    let request = ViewsRequest::new(pins);
    let args = serde_json::to_value(&request).unwrap();
    let reply: ViewsReply =
        serde_json::from_value(answer(args.as_object().unwrap()).unwrap()).unwrap();
    reply.validate_for(&request).unwrap();
    for pin in request.pins {
        assert!(matches!(reply.views[&pin], ViewEntry::Unknown), "{pin}");
    }
}

#[test]
fn row_badges_fit_short_slots_at_phone_width() {
    // occipital-check uses eight units per character. Occipital's catalog gives a
    // short Slot twelve digit widths and a badge six units of padding per side.
    let phone_width = 320;
    let slot_width = 12 * 8;
    assert!(slot_width <= phone_width);
    for (row, expected_labels) in [
        (
            BROWSER_ROW,
            &[
                "Asked you",
                "Done",
                "Partial",
                "Refused",
                "Sign in",
                "Unknown",
            ][..],
        ),
        (
            COMPUTER_ROW,
            &["Asked you", "Done", "Partial", "Refused", "Unknown"][..],
        ),
    ] {
        let badge_source = row
            .split_once("<Slot width=\"short\" needs={outcome}>\n{outcome")
            .expect("outcome uses a short Slot")
            .1
            .split_once("</Slot>")
            .unwrap()
            .0;
        let mut labels = badge_source
            .split('"')
            .enumerate()
            .filter_map(|(index, text)| {
                (index % 2 == 1 && text.chars().next().is_some_and(char::is_uppercase))
                    .then_some(text)
            })
            .collect::<Vec<_>>();
        for label in &labels {
            let width = label.chars().count() * 8 + 2 * 6;
            assert!(
                width <= slot_width,
                "{label:?} needs {width} units, beyond the {slot_width}-unit short Slot at width 320"
            );
        }
        labels.sort_unstable();
        assert_eq!(labels, expected_labels);
    }
}

#[test]
fn views_validate_requests_and_answer_only_requested_pins() {
    let pins = published().keys().cloned().collect::<Vec<_>>();
    let (mut legacy, mut versioned) = (0, 0);
    for pin in &pins {
        match VersionedSchemaPin::parse(pin).unwrap() {
            VersionedSchemaPin::Tp1(_) => legacy += 1,
            VersionedSchemaPin::Tp2(_) => versioned += 1,
            _ => panic!("unexpected pin scheme: {pin}"),
        }
    }
    assert_eq!(legacy, 9);
    assert_eq!(versioned, 6);
    let request = cortexkit_role_tool_provider::views::ViewsRequest::new(vec![
        pins[0].clone(),
        pins[0].clone(),
        "not-a-served-pin".into(),
    ]);
    let answer = answer(serde_json::to_value(&request).unwrap().as_object().unwrap()).unwrap();
    let reply: ViewsReply = serde_json::from_value(answer).unwrap();
    reply.validate_for(&request).unwrap();
    assert_eq!(reply.views.len(), 2);
    assert!(matches!(reply.views[&pins[0]], ViewEntry::Manifest(_)));
    assert!(matches!(
        reply.views["not-a-served-pin"],
        ViewEntry::Unknown
    ));
    assert_eq!(
        super::answer(json!({"pins":[]}).as_object().unwrap()).unwrap(),
        json!({"views":{}})
    );
    for (args, field) in [
        (json!({}), "pins"),
        (json!({"pins":null}), "pins"),
        (json!({"pins":["bad pin"]}), "pins[0]"),
        (json!({"pins":vec!["pin";65]}), "pins"),
        (json!({"pins":[],"extra":true}), "extra"),
    ] {
        let error = super::answer(args.as_object().unwrap()).unwrap_err();
        assert_eq!(error.code, "invalid_request");
        assert_eq!(error.detail.unwrap()["field"], field);
    }
}

#[test]
fn linux_desktop_view_matches_the_release_actions() {
    assert_eq!(
        manifest::sha256_hex(LINUX_DESKTOP_PUBLISHED.as_bytes()),
        "c86e2d8b47e012d46397db1f94d1752c852ed50ad68bf8d37229ba2f8ee83c45"
    );
    let entries: BTreeMap<String, Value> = serde_json::from_str(LINUX_DESKTOP_PUBLISHED).unwrap();
    assert_eq!(entries.len(), 1);
    let (pin, entry) = entries.first_key_value().unwrap();
    let schema = &entry["tool"]["input_schema"];
    let actions = schema["properties"]["action"]["enum"].as_array().unwrap();
    assert_eq!(actions.len(), 12);
    assert!(!actions.contains(&json!("press_point")));
    assert!(actions.contains(&json!("takeover_click")));
    assert!(published()[pin].check_pin(pin).unwrap());
    #[cfg(target_os = "linux")]
    {
        let mut context = default_computer_context();
        context.inputs.release_signing_topology_revision = Some("fixture-signing-topology".into());
        context.inputs.attendance_contract_owner = Some("fixture-owner".into());
        context.inputs.attendance_contract_revision = Some("fixture-contract".into());
        context.inputs.linux = computer::platform::LinuxReleaseInputs {
            app_identity: Some("fixture-identity".into()),
            semantic: Some("fixture-semantic".into()),
            launch: Some("fixture-launch".into()),
            x11_capture: Some("fixture-capture".into()),
            x11_fronting: Some("fixture-fronting".into()),
            x11_takeover: Some("fixture-takeover".into()),
        };
        let admitted = computer_release_evidence(&context).advertised_capabilities;
        let tool = flat_tools::computer_tool(&admitted).unwrap();
        assert_eq!(
            cortexkit_role_tool_provider::catalog::structural_schema(&tool.schema),
            *schema
        );
    }
}

#[test]
fn browser_region_view_matches_its_published_definition() {
    assert_eq!(
        manifest::sha256_hex(BROWSER_REGIONS_PUBLISHED.as_bytes()),
        "187c22dd0ad8000fe043d58b9e6e91473cd76753483b8b9b7152ee3679bec363"
    );
    let additions: BTreeMap<String, Value> =
        serde_json::from_str(BROWSER_REGIONS_PUBLISHED).unwrap();
    assert_eq!(additions.len(), 1);
    let (pin, entry) = additions.first_key_value().unwrap();
    assert_eq!(
        entry["tool"]["input_schema"]["properties"]["region"]["type"],
        "object"
    );
    assert!(published()[pin].check_pin(pin).unwrap());
}

/// Regenerate the occipital-check view documents and sample calls from the
/// same definitions the catalog uses.
/// Published schemas, reads and stored tool definitions are deliberately not
/// regenerated here: each pin is served from what was published, never from
/// today's code. This generator only reprints a new entry's definition: its
/// pinned schema is the structural form, which a tp1 pin hashes.
#[test]
#[ignore = "generator: explicit fixture generator"]
fn export_checker_inputs() {
    let root = std::env::var_os("CK_TOOL_VIEW_CHECK_OUTPUT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/tool-views")
        });
    let mut browser_entries = BTreeMap::new();
    for tool in current_definitions_requiring_views() {
        let name = if tool.name == flat_tools::BROWSER_USE {
            "browser"
        } else {
            "computer"
        };
        let templates = tool_templates(&tool.name, &tool.input_schema);
        let view = ViewManifest::new(tool_display::schema(), vec![], templates)
            .with_template_revision(TEMPLATE_REVISION)
            .with_tool(ViewTool::new(
                &tool.name,
                cortexkit_role_tool_provider::catalog::structural_schema(&tool.input_schema),
                tool.semantics,
            ));
        let input = if name == "browser" {
            json!({"action":"snapshot","url":"https://example.com/start"})
        } else {
            json!({"action":"read_state","target":"Notes"})
        };
        let mut samples = vec![];
        for record in [
            Value::Null,
            json!({"outcome":"success","durationMs":1200,"queuedMs":12,"heldMs":500,"postsReturned":0,"site":"https://example.com:8443"}),
            json!({"outcome":"held","reason":"consent","durationMs":20}),
            json!({"outcome":"held","reason":"login_handoff","durationMs":20}),
            json!({"outcome":"error","reason":"screen_locked","durationMs":20}),
            json!({"outcome":"partial","reason":"outcome_unknown","durationMs":20}),
        ] {
            samples.push(if record.is_null() {
                json!({"input":input})
            } else {
                json!({"input":input,"record":record})
            });
        }
        for completion in [
            json!({"outcome":"success","durationMs":1500}),
            json!({"outcome":"error","reason":"consent_declined"}),
        ] {
            samples.push(json!({"input":input,"record":{"outcome":"held","reason":"consent","durationMs":20},"completion":completion}));
        }
        for reason in [
            "element_disabled",
            "point_in_another_window",
            "consent_expired",
            "state_changed_by_person",
            "operator_app_blocked",
            "scope_ended",
            "cancelled",
            "some_future_reason",
        ] {
            samples.push(
                json!({"input":input,"record":{"outcome":"error","reason":reason,"durationMs":20}}),
            );
        }
        for reason in ["consent", "login_handoff"] {
            let long_place = if name == "browser" {
                json!({"action":"snapshot","url":"https://a-long-site-name-for-phone-layout.example.com/page"})
            } else {
                json!({"action":"read_state","target":"A long app name that must not crowd the outcome badge"})
            };
            samples.push(json!({"input":long_place,"record":{"outcome":"held","reason":reason,"durationMs":20}}));
        }
        if name == "browser" {
            samples.push(json!({"input":{"browser":"user","action":"status"},"record":{"outcome":"success","durationMs":10}}));
            samples.push(json!({"input":{"action":"type","text":"Text kept only on the page"},"record":{"outcome":"success","durationMs":10}}));
            samples.push(json!({"input":{"action":"press_key","key":"enter"},"record":{"outcome":"success","durationMs":10}}));
            samples.push(json!({"input":{"browser":"user","action":"release_tab","tab":"tab-example"},"record":{"outcome":"success","durationMs":10}}));
            samples.push(json!({"input":{"action":"fill_login","secret":"must-not-render","username_ref":"user","password_ref":"pass","otp_ref":"otp"},"record":{"outcome":"success","durationMs":10}}));
            samples.push(json!({"input":{"action":"navigate","url":"https://user:password@example.com:8443/path?q=1#fragment"}}));
            samples.push(json!({"input":{"action":"navigate","url":"https://[::1]:8443/path"},"record":{"outcome":"success","durationMs":10,"site":"https://[::1]:8443"}}));
            samples.push(json!({"input":{"action":"navigate","url":"https://example.com/start"},"record":{"outcome":"held","reason":"consent","durationMs":20,"site":"https://example.com"},"completion":{"outcome":"error","reason":"consent_declined"}}));
        } else {
            samples.push(json!({"input":{"action":"open_app","target":"com.apple.Notes"},"record":{"outcome":"success","durationMs":10}}));
            samples.push(json!({"input":{"action":"read_state","app":"com.apple.Notes"},"record":{"outcome":"success","durationMs":10}}));
            samples.push(json!({"input":{"action":"read_state","target":"Notes.app for Work"},"record":{"outcome":"success","durationMs":10}}));
            samples.push(json!({"input":{"action":"write_text","target":"Notes","text":"Text kept only on the page"},"record":{"outcome":"success","durationMs":10}}));
            samples.push(json!({"input":{"action":"wait","app":"Notes"},"record":{"outcome":"success","durationMs":10}}));
            samples.push(json!({"input":{"action":"read_state","target":"com.apple.TextEdit","bring_to_front":true},"record":{"outcome":"success","durationMs":20,"app":"com.apple.TextEdit"}}));
            samples.push(json!({"input":{"action":"write_text","element_id":"elem-1","text":"Text kept only on the page","write_mode":"replace_value"},"record":{"outcome":"error","reason":"state_changed_by_person","durationMs":20,"app":"com.apple.TextEdit"}}));
            samples.push(json!({"input":{"action":"press_element","element_id":"elem-1"},"record":{"outcome":"success","durationMs":20,"app":"com.apple.TextEdit"}}));
            samples.push(json!({"input":{"action":"press_element","element_id":"elem-1"},"record":{"outcome":"held","reason":"consent","durationMs":20,"app":"com.apple.Notes"},"completion":{"outcome":"error","reason":"consent_declined"}}));
            samples.push(json!({"input":{"action":"press_element","element_id":"elem-1"},"record":{"outcome":"held","reason":"consent","durationMs":20,"app":"program.exe"},"completion":{"outcome":"error","reason":"consent_declined"}}));
        }
        let check = json!({"input_schema":tool.input_schema,"view":view,"samples":samples});
        std::fs::write(
            root.join(format!("{name}-check.json")),
            format!("{}\n", serde_json::to_string_pretty(&check).unwrap()),
        )
        .unwrap();
        if name == "browser" && std::env::var_os("CK_TOOL_VIEW_CHECK_OUTPUT").is_some() {
            browser_entries.insert(
                pin(&tool),
                json!({"record_schema":view.record_schema,"reads":view.reads,"tool":view.tool}),
            );
        }
        println!(
            "{} {}",
            pin(&tool),
            serde_json::to_string(&json!({
                "record_schema": tool_display::schema(),
                "reads": [],
                "tool": ViewTool::new(
                    &tool.name,
                    cortexkit_role_tool_provider::catalog::structural_schema(&tool.input_schema),
                    tool.semantics,
                ),
            }))
            .unwrap()
        );
    }
    if !browser_entries.is_empty() {
        std::fs::write(
            root.join("published-v8.json"),
            format!(
                "{}\n",
                serde_json::to_string_pretty(&browser_entries).unwrap()
            ),
        )
        .unwrap();
    }
}
