use std::borrow::Cow;
use std::collections::BTreeMap;

use cortexkit_role_tool_provider::catalog::{CapabilityGuide, CatalogTool, GuideSection};

use crate::flat_tools::System;

pub(super) const BROWSER_TAG: &str = "browser.use/v1";
pub(super) const COMPUTER_TAG: &str = "computer.use/v1";
const CODEMODE_TAG: &str = "basal:codemode/v1";
const CLASSIFY_TAG: &str = "llm.classify/v1";

const COMPUTER_MAIN: &str = include_str!("../../resources/capability_guides/computer/main.md");

/// The actions that the catalog's computer tool offers.
fn served_actions(tools: &[CatalogTool]) -> Vec<String> {
    tools
        .iter()
        .filter(|tool| tool.name == crate::flat_tools::COMPUTER_USE)
        .filter_map(|tool| tool.input_schema["properties"]["action"]["enum"].as_array())
        .flatten()
        .filter_map(|action| action.as_str().map(str::to_owned))
        .collect()
}

const TYPE_BULLET: &str = "- `type`: type `text` into the focused element of `target`.\n";
const KEYS_BULLET: &str = "- `keys`: press one chord in `target`, such as `[\"command\", \"s\"]` on macOS (modifiers `command`, `shift`, `option`, `control`).\n";
const WINDOWS_KEYS_BULLET: &str = "- `keys`: press one chord in `target`, such as `[\"control\", \"s\"]` (modifiers `control`, `shift`, and `option` for Alt).\n";
const TYPING_FRONT: &str = " Plain typing and plain keys go to the app in the background where the platform allows it. A shortcut with `command`, `control` or `option` to an app that isn't in front brings it forward for a moment, then puts the person's app back; that can also need the mouse-and-keyboard approval. If the person set app use to foreground, apps come forward and stay there.";
const WINDOWS_TYPING_FRONT: &str = " `type` and `keys` bring the app to the front for a moment for each short piece of input, then put the person's app back.";
const TAKEOVER_HEADING: &str = "### Takeover: the real mouse\n";
const AFTER_TAKEOVER: &str = "### Locked screen\n";
const BUTTON_ACTIONS: &str =
    ", `takeover_click` (`image_id`, `x`, `y`), `takeover_drag` (`image_id`, `from`, `to`) and";
const BUTTON_GRANTS: &str = "Move, click and drag also need the app's grant;";
const POINTER_PLACE: &str = "turns the wheel wherever the pointer already is.";
const WINDOWS_POINTER_PLACE: &str =
    " Neither brings an app forward: its window must be the one under the pointer.";

/// The computer guide for a build that serves `actions`.
///
/// Windows sends real keys and real mouse input by rules of its own, so once a
/// build serves any of it, the guide tells those rules and leaves out the
/// actions that aren't served. Every other build gets the guide as written.
fn computer_guide(actions: &[String], system: System) -> Cow<'static, str> {
    let serves = |action: &str| actions.iter().any(|served| served == action);
    let (typing, keys) = (serves("type"), serves("keys"));
    let pointer = serves("takeover_move") || serves("takeover_scroll");
    let buttons = serves("takeover_click") || serves("takeover_drag");
    if system != System::Windows || !(typing || keys || pointer) {
        return Cow::Borrowed(COMPUTER_MAIN);
    }
    let mut guide = COMPUTER_MAIN.replace(
        TYPING_FRONT,
        if typing && keys {
            WINDOWS_TYPING_FRONT
        } else {
            ""
        },
    );
    if !typing {
        guide = guide.replace(TYPE_BULLET, "");
    }
    guide = guide.replace(KEYS_BULLET, if keys { WINDOWS_KEYS_BULLET } else { "" });
    if !pointer {
        if let Some((start, end)) = guide.find(TAKEOVER_HEADING).zip(guide.find(AFTER_TAKEOVER)) {
            guide.replace_range(start..end, "");
        }
    } else if !buttons {
        guide = guide
            .replace(BUTTON_ACTIONS, " and")
            .replace(BUTTON_GRANTS, "Move also needs the app's grant;")
            .replace(
                POINTER_PLACE,
                &format!("{POINTER_PLACE}{WINDOWS_POINTER_PLACE}"),
            );
    }
    Cow::Owned(guide)
}

pub(super) fn add_assigned_mail(
    tools: &[CatalogTool],
    guides: &mut BTreeMap<String, CapabilityGuide>,
) {
    use crate::mail_address::ASSIGNED_READ;
    if tools
        .iter()
        .any(|tool| tool.capabilities.iter().any(|tag| tag == ASSIGNED_READ))
    {
        guides.insert(
            ASSIGNED_READ.into(),
            CapabilityGuide::new(include_str!(
                "../../resources/capability_guides/mail_apple/main.md"
            )),
        );
    }
}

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
            COMPUTER_MAIN,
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
        let guide = if tag == COMPUTER_TAG {
            computer_guide(&served_actions(tools), System::THIS)
        } else {
            Cow::Borrowed(guide)
        };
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

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOWS: [&str; 10] = [
        "read_state",
        "list_apps",
        "open_app",
        "press_element",
        "press_point",
        "write_text",
        "type",
        "keys",
        "takeover_move",
        "takeover_scroll",
    ];

    fn guide(without: &[&str], system: System) -> Cow<'static, str> {
        let actions: Vec<_> = WINDOWS
            .iter()
            .filter(|action| !without.contains(action))
            .map(|action| action.to_string())
            .collect();
        computer_guide(&actions, system)
    }

    #[test]
    fn the_guide_still_has_every_passage_that_windows_changes() {
        for passage in [
            TYPE_BULLET,
            KEYS_BULLET,
            TYPING_FRONT,
            TAKEOVER_HEADING,
            AFTER_TAKEOVER,
            BUTTON_ACTIONS,
            BUTTON_GRANTS,
            POINTER_PLACE,
        ] {
            assert_eq!(COMPUTER_MAIN.matches(passage).count(), 1, "{passage}");
        }
    }

    #[test]
    fn windows_guide_sentences_come_and_go_with_their_actions() {
        let all = guide(&[], System::Windows);
        for (sentence, actions) in [
            (WINDOWS_TYPING_FRONT, ["type"].as_slice()),
            (WINDOWS_TYPING_FRONT, &["keys"]),
            (WINDOWS_KEYS_BULLET, &["keys"]),
            (TYPE_BULLET, &["type"]),
            (WINDOWS_POINTER_PLACE, &["takeover_move", "takeover_scroll"]),
            ("takeover_scroll", &["takeover_move", "takeover_scroll"]),
        ] {
            assert!(all.contains(sentence), "{sentence}");
            assert!(
                !guide(actions, System::Windows).contains(sentence),
                "{actions:?} are gone, but their sentence stays: {sentence}"
            );
        }
        for untrue in [
            "takeover_click",
            "takeover_drag",
            "click and drag",
            TYPING_FRONT,
            KEYS_BULLET,
        ] {
            assert!(!all.contains(untrue), "{untrue}");
        }
        assert!(all.contains("`takeover_move` (`image_id`, `to`) and `takeover_scroll` (`target`"));
        assert!(all.contains("Move also needs the app's grant; scroll needs only"));
    }

    #[test]
    fn the_guide_is_unchanged_where_windows_input_is_not_served() {
        let input = ["type", "keys", "takeover_move", "takeover_scroll"];
        assert_eq!(guide(&input, System::Windows), COMPUTER_MAIN);
        assert_eq!(guide(&[], System::Other), COMPUTER_MAIN);
        assert_eq!(guide(&input, System::Other), COMPUTER_MAIN);
    }
}
