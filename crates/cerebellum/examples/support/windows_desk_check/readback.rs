use serde_json::Value;

pub(super) const EDGE_FOCUS_MARKER: &str = "CK DESK EDGE VIRTUAL";
pub(super) type FocusWitness = Option<(bool, Option<u32>)>;

pub(super) fn app_state_readback(
    reply: &Value,
    unchanged: bool,
    edge_focus: Option<impl FnOnce() -> (FocusWitness, FocusWitness)>,
) -> (bool, String) {
    let outcome = reply["outcome"].as_str().unwrap_or("unreported");
    if outcome != "completed" {
        let reason = refusal_reason(reply);
        return (
            false,
            format!("read_state refused: outcome={outcome} reason={reason}"),
        );
    }
    // The full read names the first window in the header even when its own
    // numbered line is omitted from the outline.
    let has_window = text(reply).lines().next().is_some_and(|header| {
        header
            .split_once(" · window \"")
            .is_some_and(|(_, rest)| rest.contains('"'))
    });
    let window_roots = text(reply).lines().skip(1).filter_map(window_line).count();
    let focus = edge_focus.map(|read_focus| read_focus());
    let marker_id = focus.and_then(|_| element_id(reply, EDGE_FOCUS_MARKER));
    // Without an id, the element is either missing from the read or in it more
    // than once.
    let marker_lines = focus.map(|_| {
        text(reply)
            .lines()
            .skip(1)
            .filter(|line| line.contains(EDGE_FOCUS_MARKER))
            .count()
    });
    let virtual_focus = focus.map(|(before, after)| {
        before == Some((true, None))
            && after == before
            && marker_id.is_some_and(|id| reply["focused_element_id"] == id)
    });
    (
        has_window && virtual_focus.unwrap_or(true) && unchanged,
        format!("window_in_state_header={has_window} numbered_window_roots={window_roots} foreground_unchanged={unchanged} numbered_elements={} virtual_focus_marker_lines={marker_lines:?} virtual_focus_marker_id={marker_id:?} virtual_focus_marker_selected={virtual_focus:?} independent_uia_focus_(marker,native_hwnd)_before_after={focus:?} focused_id={}", element_count(reply), reply["focused_element_id"]),
    )
}

fn refusal_reason(reply: &Value) -> &str {
    reply["reason"]
        .as_str()
        .or_else(|| reply["detail"]["reason"].as_str())
        .unwrap_or("unreported")
}

pub(super) fn text(reply: &Value) -> &str {
    reply["state_text"].as_str().unwrap_or_default()
}

pub(super) fn stall_recovered(reply: &Value) -> bool {
    reply["outcome"] == "completed"
        && reply["unreadable_subtrees"].as_u64() == Some(0)
        && reply["truncation"].is_null()
}

pub(super) fn foreground_block_refused(reply: &Value, posts: Option<usize>) -> bool {
    reply["outcome"] == "observer_unavailable"
        && reply["reason"] == "hardware_input_observer_unavailable"
        && reply["remedy"]
            .as_str()
            .is_some_and(|remedy| remedy.contains("Nothing was sent."))
        && posts == Some(0)
}

fn numbered_line(line: &str) -> Option<(&str, &str)> {
    let (id, description) = line.split_once(' ')?;
    let (tag, number) = id.split_at_checked(2)?;
    (tag.bytes().all(|byte| byte.is_ascii_lowercase())
        && !number.is_empty()
        && number.bytes().all(|byte| byte.is_ascii_digit()))
    .then_some((id, description))
}

pub(super) fn element_id<'a>(reply: &'a Value, needle: &str) -> Option<&'a str> {
    unique_element_id(reply, |description| description.contains(needle))
}

fn unique_element_id(reply: &Value, matches: impl Fn(&str) -> bool) -> Option<&str> {
    let mut ids = text(reply)
        .lines()
        .skip(1)
        .filter_map(|line| numbered_line(line.trim_start()))
        .filter_map(|(id, description)| matches(description).then_some(id));
    let first = ids.next()?;
    ids.next().is_none().then_some(first)
}

pub(super) fn password_element_id(reply: &Value) -> Option<&str> {
    unique_element_id(reply, |description| {
        description
            .strip_prefix("secure text field")
            .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', ',']))
    })
}

/// How many numbered element lines the read's outline has.
pub(super) fn element_count(reply: &Value) -> usize {
    text(reply)
        .lines()
        .skip(1)
        .filter(|line| numbered_line(line.trim_start()).is_some())
        .count()
}

/// The first element whose description has `name` as a whole word, with
/// words split at whitespace and quotes. Unlike `element_id`, a name that
/// appears on several elements still finds the first of them.
pub(super) fn first_element_named<'a>(reply: &'a Value, name: &str) -> Option<&'a str> {
    text(reply)
        .lines()
        .skip(1)
        .filter_map(|line| numbered_line(line.trim_start()))
        .find(|(_, description)| {
            description
                .split(|ch: char| ch == '"' || ch.is_whitespace())
                .any(|word| word == name)
        })
        .map(|(id, _)| id)
}

fn window_line(line: &str) -> Option<(&str, &str)> {
    let (id, description) = numbered_line(line)?;
    let title = if description == "window" {
        ""
    } else {
        description.strip_prefix("window ")?
    };
    // A window can carry a renderer marker such as `(focused)` before its title.
    let title = if title.starts_with('(') {
        title.split_once(')')?.1.trim_start()
    } else {
        title
    };
    Some((id, title))
}

pub(super) fn fixture_zoom_matches(reply: &Value, id: &str, title: &str) -> bool {
    // The header can still name the first window of the full app state.
    let mut roots = text(reply).lines().skip(1).filter_map(window_line);
    reply["outcome"] == "completed" && roots.next() == Some((id, title)) && roots.next().is_none()
}

pub(super) fn fixture_root_element_ids<'a>(
    reply: &'a Value,
    first: &str,
    second: &str,
) -> Result<(&'a str, &'a str), Box<dyn std::error::Error>> {
    let outcome = reply["outcome"].as_str().unwrap_or("unreported");
    if outcome != "completed" {
        let reason = refusal_reason(reply);
        return Err(format!(
            "fixture S.two read_state did not complete: outcome={outcome} reason={reason}"
        )
        .into());
    }
    let root = |title| {
        let mut ids = text(reply)
            .lines()
            .skip(1)
            .filter_map(window_line)
            .filter_map(|(id, label)| (label == title).then_some(id));
        let first = ids.next()?;
        ids.next().is_none().then_some(first)
    };
    let a = root(first).ok_or("fixture window A was not identified in state")?;
    let b = root(second).ok_or("fixture window B was not identified in state")?;
    Ok((a, b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn windows_desk_stall_recovery_requires_an_explicit_complete_read() {
        assert!(stall_recovered(
            &json!({"outcome":"completed","unreadable_subtrees":0})
        ));
        for reply in [
            json!({"outcome":"completed"}),
            json!({"outcome":"completed","unreadable_subtrees":1}),
            json!({"outcome":"completed","unreadable_subtrees":0,"truncation":"limited"}),
            json!({"outcome":"timed_out","unreadable_subtrees":0}),
        ] {
            assert!(!stall_recovered(&reply), "{reply}");
        }
    }

    #[test]
    fn windows_desk_foreground_refusal_requires_zero_observed_posts() {
        let reply = json!({
            "outcome":"observer_unavailable",
            "reason":"hardware_input_observer_unavailable",
            "remedy":"Nothing was sent. Call read_state again."
        });
        assert!(foreground_block_refused(&reply, Some(0)));
        assert!(!foreground_block_refused(&reply, None));
        assert!(!foreground_block_refused(&reply, Some(1)));
        let mut unknown = reply.clone();
        unknown["outcome"] = json!("dispatch_outcome_unknown");
        assert!(!foreground_block_refused(&unknown, Some(0)));
        let mut no_delivery_claim = reply;
        no_delivery_claim["remedy"] = json!("Call read_state again.");
        assert!(!foreground_block_refused(&no_delivery_claim, Some(0)));
    }

    #[test]
    fn windows_desk_owned_read_reports_refusal_without_checking_focus() {
        let refusal = json!({
            "outcome": "consent_unavailable",
            "detail": {"reason": "app_identity_unreadable"},
        });
        let (passed, detail) = app_state_readback(
            &refusal,
            true,
            Some(|| panic!("a refused read must not check UIA focus")),
        );
        assert!(!passed);
        assert_eq!(
            detail,
            "read_state refused: outcome=consent_unavailable reason=app_identity_unreadable"
        );
    }

    #[test]
    fn windows_desk_owned_read_requires_the_virtual_focus_witness_and_reply_to_agree() {
        let completed = json!({
            "outcome": "completed",
            "state_text": format!("Fixture · window \"\" · focused vi28\n  vi28 text area {EDGE_FOCUS_MARKER}\n"),
            "focused_element_id": "vi28",
        });
        let virtual_marker = Some((true, None));
        let matching_focus = || (virtual_marker, virtual_marker);
        assert!(app_state_readback(&completed, true, Some(matching_focus)).0);
        assert!(!app_state_readback(&completed, false, Some(matching_focus)).0);
        assert!(!app_state_readback(&completed, true, Some(|| (None, virtual_marker))).0);
        assert!(!app_state_readback(&completed, true, Some(|| (virtual_marker, None))).0);
        assert!(
            !app_state_readback(
                &completed,
                true,
                Some(|| (Some((true, Some(99))), virtual_marker))
            )
            .0
        );

        for (page, lines) in [
            (String::new(), 0),
            (
                format!("  vi28 text area {EDGE_FOCUS_MARKER}\n").repeat(2),
                2,
            ),
        ] {
            let mut read = completed.clone();
            read["state_text"] = json!(format!("Fixture · window \"\"\n  vi1 button Back\n{page}"));
            let (passed, detail) = app_state_readback(&read, true, Some(matching_focus));
            assert!(!passed);
            assert!(
                detail.contains(&format!(
                    "numbered_elements={} virtual_focus_marker_lines=Some({lines}) virtual_focus_marker_id=None",
                    lines + 1
                )),
                "{detail}"
            );
        }

        let mut wrong_id = completed.clone();
        wrong_id["focused_element_id"] = json!("vi1");
        assert!(!app_state_readback(&wrong_id, true, Some(matching_focus)).0);

        let mut no_window = completed;
        no_window["state_text"] = json!(format!(
            "Fixture · focused vi28\n  vi28 text area {EDGE_FOCUS_MARKER} AXWindow\n"
        ));
        assert!(!app_state_readback(&no_window, true, Some(matching_focus)).0);
    }

    const FIRST: &str = "CK Desk Fixture A";
    const SECOND: &str = "CK Desk Fixture B";

    #[test]
    fn windows_desk_fixture_zoom_uses_the_outline_not_the_app_header() {
        let zoom = |outline: &str| {
            json!({
                "outcome": "completed",
                "state_text": format!("Fixture · window \"{SECOND}\"\n{outline}"),
            })
        };
        let root = format!("rc91 window {FIRST}\n  rc92 button CK DESK INVOKE\n");
        assert!(fixture_zoom_matches(&zoom(&root), "rc91", FIRST));
        assert!(!fixture_zoom_matches(&zoom(&root), "rc90", FIRST));
        let both = zoom(&format!("{root}rc90 window {SECOND}\n"));
        assert!(!fixture_zoom_matches(&both, "rc91", FIRST));
        let child = zoom(&format!("  rc91 window {FIRST}\n"));
        assert!(!fixture_zoom_matches(&child, "rc91", FIRST));
    }

    #[test]
    fn windows_desk_fixture_password_requires_one_rendered_secure_role() {
        let read = |outline: &str| json!({"state_text": format!("Fixture\n{outline}")});
        let outline = "  rc93 text field, Value: CK DESK ORDINARY\n  rc94 secure text field, Value: [value withheld]\n  rc95 text secure text field\n";
        assert_eq!(password_element_id(&read(outline)), Some("rc94"));
        let two = read(&format!(
            "{outline}  rc96 secure text field (focused), Value: [value withheld]\n"
        ));
        assert_eq!(password_element_id(&two), None);
        assert_eq!(
            password_element_id(&read("  rc93 text AXSecureTextField\n")),
            None
        );
    }

    #[test]
    fn windows_desk_fixture_reports_state_refusal_before_parsing_windows() {
        for (fields, reason) in [
            (json!({"reason": "no_agent_session"}), "no_agent_session"),
            (
                json!({"detail": {"reason": "app_identity_unreadable"}}),
                "app_identity_unreadable",
            ),
        ] {
            let mut refusal = fields;
            refusal["outcome"] = json!("consent_unavailable");
            assert_eq!(
                fixture_root_element_ids(&refusal, FIRST, SECOND)
                    .unwrap_err()
                    .to_string(),
                format!("fixture S.two read_state did not complete: outcome=consent_unavailable reason={reason}")
            );
        }

        let completed = json!({"outcome": "completed", "state_text": ""});
        assert_eq!(
            fixture_root_element_ids(&completed, FIRST, SECOND)
                .unwrap_err()
                .to_string(),
            "fixture window A was not identified in state"
        );
    }

    #[test]
    fn windows_desk_fixture_uses_numbered_window_lines_not_the_header_or_children() {
        let state = json!({
            "outcome": "completed",
            "state_text": format!("Fixture · window \"{FIRST}\"\nvi1 window (focused) {FIRST}\nvi2 window {SECOND}\n"),
        });
        assert_eq!(
            fixture_root_element_ids(&state, FIRST, SECOND).unwrap(),
            ("vi1", "vi2")
        );

        let mut child = state;
        child["state_text"] = json!(format!(
            "Fixture · window \"{FIRST}\"\nvi1 window {FIRST}\n  vi2 text {SECOND}\n"
        ));
        assert!(fixture_root_element_ids(&child, FIRST, SECOND).is_err());
    }

    #[test]
    fn windows_desk_packaged_reads_count_elements_and_find_a_control_by_whole_word() {
        let read = json!({
            "outcome": "completed",
            "state_text": "Settings · window \"Settings\" · System\n\
                vi1 window Settings\n  vi2 list item \"Systems\"\n  vi3 list item \"System\"\n  vi4 button System\n",
        });
        assert_eq!(element_count(&read), 4);
        assert_eq!(first_element_named(&read, "System"), Some("vi3"));
        assert_eq!(first_element_named(&read, "Home"), None);
        assert_eq!(first_element_named(&read, "Syst"), None);
        // The header names a window but is not an element.
        let header_only = json!({"state_text": "Settings · window \"System\"\n"});
        assert_eq!(element_count(&header_only), 0);
        assert_eq!(first_element_named(&header_only, "System"), None);
    }
}
