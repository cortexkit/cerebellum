//! Reference lookup for the real-browser fixture's rendered outline rows.

pub(crate) fn find_ref<'a>(text: &'a str, role: &str, label: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        let (reference, actual_role, actual_label) = parse_row(line)?;
        (actual_role == role && actual_label == label).then_some(reference)
    })
}

fn parse_row(line: &str) -> Option<(&str, &str, &str)> {
    let (reference, element) = line.trim_start().split_once(' ')?;
    if !crate::snapshot_store::valid_ref(reference) {
        return None;
    }
    let (role, details) = element.split_once(' ')?;
    let details = details
        .strip_prefix('(')
        .and_then(|states| states.split_once(") "))
        .map_or(details, |(_, label)| label);
    let label = details
        .split_once(", Value: ")
        .map_or(details, |(label, _)| label);
    let label = label
        .split_once(", Placeholder: ")
        .map_or(label, |(label, _)| label);
    Some((reference, role, label))
}

#[cfg(test)]
mod tests {
    use super::find_ref;

    #[test]
    fn focused_textbox_with_value_matches_the_enter_target() {
        let line = "    e13 textbox (focused) Fixture text, Value: typed-by-cerebellum";
        assert_eq!(find_ref(line, "textbox", "Fixture text"), Some("e13"));
        assert_eq!(find_ref(line, "textbox", "typed-by-cerebellum"), None);
    }

    #[test]
    fn button_and_textbox_lookup_ignores_state_and_value_but_not_label_or_role() {
        let outline = "Windows browser fixture · snapshot example\n\
             e10 button Toggle fixture extra\n\
             e11 textbox Toggle fixture, Value: off\n\
             e12 button (focused, pressed) Toggle fixture, Value: on\n\
             e13 textbox Other field, Value: Fixture text\n\
             e14 textbox Fixture text, Placeholder: Enter text";
        assert_eq!(find_ref(outline, "button", "Toggle fixture"), Some("e12"));
        assert_eq!(find_ref(outline, "textbox", "Fixture text"), Some("e14"));
        assert_eq!(find_ref(outline, "checkbox", "Toggle fixture"), None);
        assert_eq!(find_ref(outline, "textbox", "off"), None);
    }
}
