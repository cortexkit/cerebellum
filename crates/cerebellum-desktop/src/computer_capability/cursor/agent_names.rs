#[cfg(any(target_os = "macos", test))]
pub(super) use cerebellum_permissions::agent_grants::agent_names::Names;

#[cfg(any(target_os = "macos", test))]
pub(super) fn heading(name: Option<&str>, app: &str) -> String {
    let text = name.map_or_else(|| app.to_string(), |name| format!("{name} is using {app}"));
    if text.chars().count() <= 128 {
        text
    } else {
        let mut text: String = text.chars().take(127).collect();
        text.push('…');
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_headings_use_each_agents_registry_row_and_never_the_raw_id() {
        let mut names = Names::default();
        assert!(names.apply(br#"{"result":{"token":"one","agents":[{"agentId":"a","displayName":"CEREB"},{"agentId":"b","displayName":"ENTO"},{"agentId":"c","displayName":42}]}}"#));
        assert_eq!(
            heading(names.known("a").as_deref(), "TextEdit"),
            "CEREB is using TextEdit"
        );
        assert_eq!(
            heading(names.known("b").as_deref(), "Mail"),
            "ENTO is using Mail"
        );
        assert_eq!(heading(names.known("c").as_deref(), "TextEdit"), "TextEdit");
        assert_eq!(
            heading(names.known("agent_unknown").as_deref(), "TextEdit"),
            "TextEdit"
        );
    }
}
