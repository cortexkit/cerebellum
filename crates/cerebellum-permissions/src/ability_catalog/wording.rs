//! Draft wording for catalog install reviews and installed-ability refusals.

use crate::{ability_grants::Reach, consent_card::Phrase};

pub const TURN_ON_REMEDY: &str = "Turn on this ability in this Fonso's settings.";

pub struct RefusalText {
    pub message: &'static str,
    pub remedy: &'static str,
}

pub fn catalog_refusal(code: &str) -> serde_json::Value {
    use serde_json::json;

    refusal_text(code).map_or_else(
        || json!({"outcome": code}),
        |text| json!({"outcome": code, "message": text.message, "remedy": text.remedy}),
    )
}

pub fn refusal_text(code: &str) -> Option<RefusalText> {
    let (message, remedy) = match code {
        "ability_host_unavailable" => (
            "Installed abilities aren't available in this build of Browser and Computer Use.",
            "Use a built-in ability, or update Browser and Computer Use.",
        ),
        "ability_version_revoked" => (
            "The publisher withdrew this version.",
            "Remove it, or install a fixed version from the Catalog page.",
        ),
        "ability_off" => ("This ability is off for this Fonso.", TURN_ON_REMEDY),
        "platform_unlisted" => (
            "The publisher doesn't list support for this computer's platform.",
            "Use this ability on a computer that it supports.",
        ),
        "reach_unenforceable" => (
            "Browser and Computer Use can't enforce this ability's access limits on this computer.",
            "Use this ability on a computer where Browser and Computer Use can enforce its access limits.",
        ),
        super::copy_store::CopyInvalid::CODE => (
            "The local copy of this ability is missing or didn't pass verification.",
            "Remove the ability and reinstall it from the Catalog page.",
        ),
        "ability_module_invalid" => (
            "Browser and Computer Use couldn't load this ability's module.",
            "Install a fixed version from the Catalog page, or use another ability.",
        ),
        "ability_deadline" => (
            "The ability ran out of time.",
            "Try again with less work in one call or a longer call timeout.",
        ),
        _ => return None,
    };
    Some(RefusalText { message, remedy })
}

pub(crate) fn audit_sentence(publisher_scope: &str) -> Option<Phrase> {
    (publisher_scope != "@cortexkit").then_some(Phrase::NotAudited)
}

pub(crate) fn acts_sentence(acts: bool) -> Phrase {
    if acts {
        Phrase::CanReadAndAct
    } else {
        Phrase::CanRead
    }
}

pub fn card_block(
    name: &str,
    version: &str,
    title: Option<&str>,
    acts: bool,
    reach: &Reach,
    needed_by: Option<&[String]>,
) -> String {
    let title = title.unwrap_or(name);
    let mut first_line = format!("{title} ({name} · version {version})");
    if let Some(roots) = needed_by {
        first_line.push_str(&format!(", needed by {}", roots.join(", ")));
    }

    let mut lines = vec![first_line];
    let publisher_scope = name.split_once('/').map_or(name, |(scope, _)| scope);
    if let Some(sentence) = audit_sentence(publisher_scope) {
        lines.push(sentence.english());
    }
    lines.push(acts_sentence(acts).english());
    if !reach.apps.is_empty() {
        let apps: Vec<_> = reach.apps.iter().map(|app| app.title.as_str()).collect();
        lines.push(format!("Apps: {}.", apps.join(", ")));
    }
    if !reach.sites.is_empty() {
        lines.push(format!("Sites: {}.", reach.sites.join(", ")));
    }
    lines.push("Each Fonso can use it only after you turn it on in that Fonso's settings.".into());
    lines.join("\n")
}
