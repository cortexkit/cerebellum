use super::*;

/// The apps' translators and the check of a release both read this file.
#[cfg(not(notes_reviewed))]
const PUBLISHED: &str = include_str!("../../../../docs/module/causes-cerebellum.json");

#[cfg(not(notes_reviewed))]
#[test]
fn the_published_list_is_the_one_of_this_program() {
    if let Some(path) = std::env::var_os("CEREBELLUM_WRITE_CAUSES") {
        std::fs::write(path, printed_list()).unwrap();
        return;
    }
    assert_eq!(
        PUBLISHED,
        printed_list(),
        "write docs/module/causes-cerebellum.json again with `ck-cerebellum --causes`"
    );
}

#[test]
fn the_list_keeps_the_rules_of_its_schema_and_stands_in_order() {
    let parsed = cortexkit_causes::CauseList::parse(printed_list()).unwrap();
    assert_eq!(parsed.owner, "cerebellum");
    assert_eq!(parsed.causes.len(), Code::ALL.len());
    for (definition, code) in DEFINITIONS.iter().zip(Code::ALL) {
        // A code and its place in the list belong together.
        let sent = if definition.values.iter().any(|value| value.name == "store") {
            code.about(Token::Mail)
        } else {
            code.cause()
        };
        assert_eq!(sent.code, definition.code);
        assert!(sent.group.known(), "{}", definition.code);
    }
    assert!(DEFINITIONS
        .windows(2)
        .all(|pair| pair[0].code < pair[1].code));
}

/// Whoever translates reads one short paragraph, not a report for operators.
#[test]
fn every_entry_says_in_plain_words_when_it_happens() {
    for definition in DEFINITIONS {
        let about = definition.about;
        assert!(
            about.ends_with('.') && about.len() > 60,
            "{}",
            definition.code
        );
        assert!(!about.contains(['\u{2014}', '\n']), "{}", definition.code);
    }
}

#[test]
fn every_store_has_a_word() {
    for info in cerebellum_ability::tokens::TOKENS {
        let cause = Code::StoreSlow.about(info.token);
        assert!(LIST.to_list().allows(&cause).is_ok(), "{:?}", info.token);
    }
}

#[test]
fn a_list_has_eight_causes_at_most_and_is_never_empty() {
    assert!(of_codes(std::iter::empty()).is_none());
    let all = of_codes(Code::ALL.iter().copied()).unwrap();
    assert_eq!(all.len(), 8);
    assert_eq!(all.first().code, DEFINITIONS[0].code);
}

#[test]
fn an_answer_and_an_error_keep_everything_that_they_had() {
    let state = beside(json!({"outcome": "x"}), Code::StillStarting.cause());
    let cause = json!({"code": "still_starting", "group": "wait"});
    assert_eq!(state, json!({"outcome": "x", "causes": [cause]}));
    let refused = answered_before_any_change(state);
    assert_eq!(refused["causes"][0]["started"], "no");
    let untouched = json!({"outcome": "x"});
    assert_eq!(answered_before_any_change(untouched.clone()), untouched);

    let error = ErrorBody::new("c", "m").with_detail(json!({"retryable": true}));
    let detail = in_detail(error, Code::StillStarting.cause())
        .detail
        .unwrap();
    assert_eq!(detail, json!({"retryable": true, "causes": [cause]}));
}

#[test]
fn a_folder_is_named_only_if_it_can_be_shown() {
    let folder = std::path::Path::new("/home/ada/.local/share/cortexkit/cerebellum");
    let cause = Code::PermissionFolderUnsafe.in_folder(folder);
    let sent = serde_json::to_value(&cause).unwrap();
    assert_eq!(sent["values"], json!({"folder": folder}));
    for unshowable in ["/home/a\nb".to_owned(), format!("/{}", "a".repeat(400))] {
        let cause = Code::PermissionFolderUnsafe.in_folder(unshowable.as_ref());
        assert_eq!(cause, Code::PermissionFolderUnsafe.cause());
    }
}
