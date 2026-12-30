use serde_json::json;

use super::*;

#[test]
fn finds_all_top_level_names_before_duplicate_members_are_collapsed() {
    for (first, last) in [("ability_use", "other"), ("other", "ability_use")] {
        let body =
            format!(r#"{{"na\u006de":"{first}","arguments":{{"name":"nested"}},"name":"{last}"}}"#);
        assert_eq!(
            top_level_names(body.as_bytes()).unwrap(),
            [json!(first), json!(last)]
        );
        assert_eq!(
            unique_top_level(body.as_bytes()).unwrap_err().reason,
            CommandReason::DuplicateMember
        );
    }
    assert_eq!(
        top_level_names(br#"{"name":null,"name":{"unrelated":"value"},"name":"ability_\u0075se"}"#)
            .unwrap(),
        [
            json!(null),
            json!({"unrelated":"value"}),
            json!("ability_use")
        ],
    );
}

#[test]
fn distinguishes_envelope_and_nested_duplicates_including_escaped_keys() {
    for body in [
        br#"{"call_key":0,"call_\u006bey":1}"#.as_slice(),
        br#"{"arguments":{},"arg\u0075ments":{}}"#,
    ] {
        assert_eq!(
            unique_top_level(body).unwrap_err().reason,
            CommandReason::DuplicateMember
        );
    }
    for body in [
        br#"{"arguments":{"inp\u0075t":[{"private-marker":0,"private-marker":1}]}}"#.as_slice(),
        br#"{"arguments":{"input":{"fr\u006fm":null,"from":1}}}"#,
    ] {
        unique_top_level(body).unwrap();
        let error = unique_all_levels(body).unwrap_err();
        assert_eq!(error.reason, CommandReason::DuplicateMember);
        assert_eq!(error.field, "");
        assert!(!format!("{error:?}").contains("private-marker"));
    }
}

#[test]
fn slices_just_the_selected_value_with_its_original_spelling() {
    let input = br#"{ "subject":"one \u007b brace", "array": [ 1.0, {}, [], true ]  }"#;
    let mut body =
        br#"{"input":false,"arg\u0075ments":{"nested":{"input":5},"inp\u0075t":   "#.to_vec();
    body.extend_from_slice(input);
    body.extend_from_slice(br#"   },"trailing":[1]}"#);
    assert_eq!(input_span(&body).unwrap(), Some(input.as_slice()));
    assert_eq!(
        input_span(br#"{"arguments":{"input": null  }}"#).unwrap(),
        Some(b"null".as_slice())
    );
    assert_eq!(
        input_span(br#"{"different":{"arguments":{"input":true}},"arguments":[{"input":2}]}"#)
            .unwrap(),
        None
    );

    let padded = format!(
        r#"{{"arguments":{{"input":{{{}"to":[]}}}}}}"#,
        " ".repeat(512 * 1024)
    );
    assert!(input_span(padded.as_bytes()).unwrap().unwrap().len() > 512 * 1024);
}

#[test]
fn refuses_to_extract_an_ambiguous_or_malformed_input_span() {
    for body in [
        br#"{"arguments":{"input":1,"\u0069nput":2}}"#.as_slice(),
        br#"{"arguments":null,"arguments":{"input":0}}"#,
    ] {
        assert_eq!(
            input_span(body).unwrap_err().reason,
            CommandReason::DuplicateMember
        );
    }
    let malformed = br#"{"arguments":{"input":true,}}"#;
    assert_eq!(
        input_span(malformed).unwrap_err().reason,
        CommandReason::NotJson
    );
    assert_eq!(
        top_level_names(malformed).unwrap_err().reason,
        CommandReason::NotJson
    );
}
