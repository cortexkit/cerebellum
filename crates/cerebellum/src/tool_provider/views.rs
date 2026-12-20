//! Display views for the apps' tool rows, served by `tool.views`.
//!
//! A view is keyed by a tp1 or tp2 schema pin, which names one identity for a
//! tool's definition. Old transcripts keep the
//! pin their call was made with, so once a pin's view is published it must keep
//! being served, with the same record schema, reads and tool definition, even
//! after the tool's definition changes. The published tables store each pin's
//! tool definition as data: the display server
//! recomputes the pin from it, so a pin that has left the current catalog still
//! renders.

use super::*;
use cortexkit_role_tool_provider::views::{
    ViewEntry, ViewManifest, ViewTool, ViewsReply, ViewsRequest,
};
use std::sync::LazyLock;

const PUBLISHED: &str = include_str!("../../resources/tool-views/published-v1.json");
const POINTER_FRONTING_PUBLISHED: &str =
    include_str!("../../resources/tool-views/published-v2.json");
const POINTER_MOVE_SCROLL_PUBLISHED: &str =
    include_str!("../../resources/tool-views/published-v3.json");
const BROWSER_FILTERED_WAIT_PUBLISHED: &str =
    include_str!("../../resources/tool-views/published-v4.json");
const BROWSER_KEYS_PUBLISHED: &str = include_str!("../../resources/tool-views/published-v5.json");
const BROWSER_REGIONS_PUBLISHED: &str =
    include_str!("../../resources/tool-views/published-v6.json");
const LINUX_DESKTOP_PUBLISHED: &str = include_str!("../../resources/tool-views/published-v7.json");
const BROWSER_RELEASE_PUBLISHED: &str =
    include_str!("../../resources/tool-views/published-v8.json");

// Freeze the source identities for the first versioned views. Tests match these
// schemas against the flat builders; later catalog changes must not unpublish them.
const VERSIONED_VIEW_SOURCES: [&str; 5] = [
    "tp1:browser_use:5b46497176a6e025850b51f527aa4d833d1b38cff32f9df6743b6ca7bb6a9a65:1",
    "tp1:computer_use:9ee42a746247a28d0b25686acd76b0687e8b6c7f439d0776fd5d6fd9cc67b9a2:1",
    "tp1:computer_use:3e33782bc32be6f74ca93bf1e6f7283076e388ad22fa9a1df475ef9086ee8370:1",
    "tp1:computer_use:60bc251692df735e657a97e196b3e10d0ae73d003b4da6a5765d2843a0d4de11:1",
    "tp1:computer_use:cc555e755e3d90bb6374d365b15cdf8709814c0d294a1b6dd523bb85cc266ab4:1",
];

// Grandfather only the identities shipped before the catalog began declaring
// versions. Adding a display view must not make its pin valid for calls.
// Browser history: original (1.0.0), filtered wait (1.1.0), keys (1.2.0),
// and regions (1.3.0). The regions schema rejects an empty snapshot_id because
// an empty ID never identified a usable snapshot. The three computer schemas
// are concurrent action-set variants at 1.0.0, not successive minor versions.
const SHIPPED_LEGACY_PINS: [&str; 7] = [
    "tp1:browser_use:1a91daf0ea738488ff8e10dbc4844f04ab333a5fbcf535823aca083c70aaabfc:1",
    "tp1:browser_use:87247b7d017d8d89804236fe6077abf3b065475fe7b650e5243a7b7b01e0587c:1",
    "tp1:browser_use:e1b534c70f50f0f50b03ab190ee62389011feac9a04dba6d54f965ac4228b786:1",
    "tp1:browser_use:5b46497176a6e025850b51f527aa4d833d1b38cff32f9df6743b6ca7bb6a9a65:1",
    "tp1:computer_use:9ee42a746247a28d0b25686acd76b0687e8b6c7f439d0776fd5d6fd9cc67b9a2:1",
    "tp1:computer_use:3e33782bc32be6f74ca93bf1e6f7283076e388ad22fa9a1df475ef9086ee8370:1",
    "tp1:computer_use:60bc251692df735e657a97e196b3e10d0ae73d003b4da6a5765d2843a0d4de11:1",
];

pub(super) fn shipped_legacy_pins() -> &'static [SchemaPin] {
    static PINS: LazyLock<[SchemaPin; SHIPPED_LEGACY_PINS.len()]> = LazyLock::new(|| {
        SHIPPED_LEGACY_PINS.map(|pin| SchemaPin::parse(pin).expect("valid shipped identity"))
    });
    PINS.as_slice()
}

const BROWSER_ROW: &str = include_str!("../../resources/tool-views/browser-row.ui");
const BROWSER_PAGE: &str = include_str!("../../resources/tool-views/browser-page.ui");
const COMPUTER_ROW: &str = include_str!("../../resources/tool-views/computer-row.ui");
const COMPUTER_PAGE: &str = include_str!("../../resources/tool-views/computer-page.ui");

/// The tool catalog the templates are written against, as `occipital-check
/// --catalog` prints it. Catalog 1.1 can change without changing our template
/// sources, but the display server refuses a template naming a retired digest.
const TOOL_CATALOG_DIGEST: &str =
    "sha256:91c70fc8da7937f8c1acfa4d7b41c0ac4a716fde3a224d14124b65bcaaedc0e1";

/// Raised whenever a template changes. A pin's record schema and reads never
/// change; the display server replaces a kept view only at a higher revision.
const TEMPLATE_REVISION: u64 = 12;

fn template(profile: &str, source: &str) -> Value {
    json!({
        "schema": "occipital.template/1", "profile": profile, "executionDialect": "1.0",
        "catalog": {"version": "1.1", "digest": TOOL_CATALOG_DIGEST},
        "reads": [], "source": source,
    })
}

fn templates(tool: &str) -> (&'static str, &'static str) {
    match tool {
        flat_tools::BROWSER_USE => (BROWSER_ROW, BROWSER_PAGE),
        flat_tools::COMPUTER_USE => (COMPUTER_ROW, COMPUTER_PAGE),
        _ => panic!("published pin has no templates"),
    }
}

fn tool_templates(tool: &str, input: &Value) -> Value {
    let (row, page) = templates(tool);
    // Older browser pins have no key property, so only rows for pins that
    // declare it can include the key in the title.
    let row = if tool == flat_tools::BROWSER_USE && input["properties"].get("key").is_some() {
        std::borrow::Cow::Owned(row.replacen(
            "input.action == \"press_key\" ? \"Press key\" : ",
            "input.action == \"press_key\" ? \"Press key: \" + (input.key ?? \"\") : ",
            1,
        ))
    } else {
        std::borrow::Cow::Borrowed(row)
    };
    let row = if tool == flat_tools::BROWSER_USE
        && input["properties"]["action"]["enum"]
            .as_array()
            .is_some_and(|actions| actions.iter().any(|action| action == "release_tab"))
    {
        std::borrow::Cow::Owned(row.replacen(
            "input.action == \"fill_login\"",
            "input.action == \"release_tab\" ? \"Return tab\" : input.action == \"fill_login\"",
            1,
        ))
    } else {
        row
    };
    json!({"row": template("tool_row", &row), "page": template("tool_page", page)})
}

/// The view for one pin, read from the published table as data. Neither the
/// record schema, the reads nor the tool definition is rebuilt from current
/// code, so a later definition change cannot alter a pin already served.
fn view(pin: &str, entry: &Value) -> ViewManifest {
    let tool = SchemaPin::parse(pin).expect("published pin").tool;
    let template = tool_templates(&tool, &entry["tool"]["input_schema"]);
    let schema = serde_json::from_value(entry["record_schema"].clone()).expect("kept schema");
    let reads = serde_json::from_value(entry["reads"].clone()).expect("kept reads");
    let tool = serde_json::from_value(entry["tool"].clone()).expect("kept tool definition");
    ViewManifest::new(schema, reads, template)
        .with_template_revision(TEMPLATE_REVISION)
        .with_tool(tool)
}

fn build_published() -> BTreeMap<String, ViewManifest> {
    let release: BTreeMap<String, Value> =
        serde_json::from_str(BROWSER_RELEASE_PUBLISHED).expect("published release tab view");
    let sources = VERSIONED_VIEW_SOURCES
        .into_iter()
        .chain(release.keys().map(String::as_str));
    let mut entries: BTreeMap<String, Value> =
        serde_json::from_str(PUBLISHED).expect("published views");
    for table in [
        POINTER_FRONTING_PUBLISHED,
        POINTER_MOVE_SCROLL_PUBLISHED,
        BROWSER_FILTERED_WAIT_PUBLISHED,
        BROWSER_KEYS_PUBLISHED,
        BROWSER_REGIONS_PUBLISHED,
        LINUX_DESKTOP_PUBLISHED,
    ] {
        let addition: BTreeMap<String, Value> =
            serde_json::from_str(table).expect("published tool views");
        for (pin, entry) in addition {
            assert!(
                entries.insert(pin, entry).is_none(),
                "a published pin must never be replaced"
            );
        }
    }
    for (pin, entry) in &release {
        assert!(
            entries.insert(pin.clone(), entry.clone()).is_none(),
            "a published pin must never be replaced"
        );
    }
    let mut views: BTreeMap<_, _> = entries
        .into_iter()
        .map(|(pin, entry)| {
            let view = view(&pin, &entry);
            (pin, view)
        })
        .collect();
    for source in sources {
        let kept = views
            .get(source)
            .expect("versioned view has a frozen source");
        let tool = kept.tool.as_ref().expect("frozen view has a tool");
        assert!(kept.check_pin(source).expect("valid frozen identity"));
        let tool =
            ViewTool::new_versioned(&tool.name, tool.input_schema.clone(), INITIAL_TOOL_VERSION);
        let pin = tool.schema_pin().expect("valid versioned view identity");
        let versioned = kept.clone().with_tool(tool);
        assert!(
            views.insert(pin, versioned).is_none(),
            "a published pin must never be replaced"
        );
    }
    views
}

fn published() -> &'static BTreeMap<String, ViewManifest> {
    static VIEWS: LazyLock<BTreeMap<String, ViewManifest>> = LazyLock::new(build_published);
    &VIEWS
}

/// Keep the bucket payload on the same builder and JSON encoding as tool.views.
pub(super) fn published_replies() -> Vec<(String, Vec<u8>)> {
    published()
        .keys()
        .map(|pin| {
            let reply = answer(json!({"pins": [pin]}).as_object().expect("request object"))
                .expect("published pin request");
            (
                pin.clone(),
                serde_json::to_vec(&reply).expect("views serialize"),
            )
        })
        .collect()
}

pub(super) fn answer(arguments: &Map<String, Value>) -> Result<Value, ErrorBody> {
    if let Some(field) = arguments.keys().find(|field| field.as_str() != "pins") {
        return Err(errors::invalid_request(field, "unknown views member"));
    }
    let request: ViewsRequest = serde_json::from_value(Value::Object(arguments.clone()))
        .map_err(|_| errors::invalid_request("pins", "expected an array of pins"))?;
    request.validate()?;
    let kept = published();
    let reply = ViewsReply::new(
        request
            .pins
            .iter()
            .map(|pin| {
                let view = kept
                    .get(pin)
                    .cloned()
                    .map(ViewEntry::Manifest)
                    .unwrap_or(ViewEntry::Unknown);
                (pin.clone(), view)
            })
            .collect(),
    );
    reply
        .validate_writer_for(&request)
        .expect("published views match their requested pins");
    Ok(serde_json::to_value(reply).expect("views serialize"))
}

#[cfg(test)]
mod tests;
