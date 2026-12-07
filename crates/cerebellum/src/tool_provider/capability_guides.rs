use std::collections::BTreeMap;

use cortexkit_role_tool_provider::catalog::{CapabilityGuide, CatalogTool, GuideSection};

pub(super) const BROWSER_TAG: &str = "browser.use/v1";
pub(super) const COMPUTER_TAG: &str = "computer.use/v1";
const CODEMODE_TAG: &str = "basal:codemode/v1";
const CLASSIFY_TAG: &str = "llm.classify/v1";

pub(super) fn for_tools(tools: &[CatalogTool]) -> BTreeMap<String, CapabilityGuide> {
    [
        (
            BROWSER_TAG,
            include_str!("../../resources/capability_guides/browser/main.md"),
            include_str!("../../resources/capability_guides/browser/codemode.md"),
            include_str!("../../resources/capability_guides/browser/classify.md"),
        ),
        (
            COMPUTER_TAG,
            include_str!("../../resources/capability_guides/computer/main.md"),
            include_str!("../../resources/capability_guides/computer/codemode.md"),
            include_str!("../../resources/capability_guides/computer/classify.md"),
        ),
    ]
    .into_iter()
    .filter(|(tag, _, _, _)| {
        tools
            .iter()
            .any(|tool| tool.capabilities.iter().any(|carried| carried == tag))
    })
    .map(|(tag, guide, codemode, classify)| {
        let guide = CapabilityGuide::new(guide)
            .with_section(GuideSection::new(vec![CODEMODE_TAG.into()], codemode))
            .with_section(GuideSection::new(
                vec![CODEMODE_TAG.into(), CLASSIFY_TAG.into()],
                classify,
            ));
        (tag.to_owned(), guide)
    })
    .collect()
}
