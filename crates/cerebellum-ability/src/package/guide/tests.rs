use super::*;

#[test]
fn namespaces_follow_the_catalog_form() {
    for accepted in ["calendar", "a", "mail2", "my_tool", &"a".repeat(32)] {
        assert!(valid_namespace(accepted), "{accepted}");
    }
    for refused in [
        "",
        &"a".repeat(33),
        "Calendar",
        "2mail",
        "_mail",
        "my-tool",
        "my.tool",
        "café",
        "constructor",
        "prototype",
        "then",
    ] {
        assert!(!valid_namespace(refused), "{refused}");
    }
}

#[test]
fn guides_must_be_nonempty_utf8_naming_the_namespace_and_every_operation() {
    let operations = ["events.list", "events.get"];
    let complete = b"Use tools.calendar.events_list (action events.list) or events.get.";
    assert_eq!(check_guide(complete, Some("calendar"), operations), Ok(()));
    // An ability without a namespace still needs every operation name.
    assert_eq!(check_guide(complete, None, operations), Ok(()));

    assert_eq!(
        check_guide(b"\xff events.list", None, operations),
        Err(GuideProblem::NotUtf8)
    );
    assert_eq!(
        check_guide(b" \n\t", None, operations),
        Err(GuideProblem::Empty)
    );
    assert_eq!(
        check_guide(b"events.list events.get", Some("calendar"), operations),
        Err(GuideProblem::NamespaceMissing("calendar".into()))
    );
    let missing = check_guide(b"calendar events.list", Some("calendar"), operations);
    assert_eq!(
        missing,
        Err(GuideProblem::OperationMissing("events.get".into()))
    );
    assert_eq!(missing.unwrap_err().missing(), Some("events.get"));
}

#[test]
fn codemode_names_replace_every_dot() {
    assert_eq!(codemode_operation_name("events.list"), "events_list");
    assert_eq!(codemode_operation_name("ping"), "ping");
}
