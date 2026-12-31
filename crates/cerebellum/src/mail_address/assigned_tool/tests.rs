use super::*;

#[test]
fn the_tool_names_only_the_two_read_operations() {
    let tool = definition();
    assert_eq!(tool.name, "mail_apple");
    assert_eq!(CAPABILITY, "mail.read/v1");
    assert!(matches!(tool.execution_mode, ExecutionMode::Pure));
    assert_eq!(
        tool.schema["required"],
        json!(["action", "assignment_id", "revision"])
    );
    assert_eq!(tool.schema["additionalProperties"], false);
    let arguments = tool.schema["properties"].as_object().unwrap();
    assert_eq!(arguments.len(), 6);
    assert_eq!(arguments["action"]["enum"], json!(["list", "open"]));
    for key in [
        "action",
        "assignment_id",
        "revision",
        "message_ref",
        "batch_ref",
        "cursor",
    ] {
        assert_eq!(arguments[key]["type"], "string");
        assert!(!arguments[key]["description"].as_str().unwrap().is_empty());
    }
}

fn listing() -> Value {
    json!({"action":"list","assignment_id":"assignment-1","revision":"7"})
}

fn invalid_call(value: &Value) {
    let Err(failure) = parse(value) else {
        panic!("a malformed request reached assignment lookup");
    };
    let result = wire(failure.reply());
    assert_eq!(result["errorCode"], "invalid_request");
    assert_eq!(
        result["content"][0]["text"],
        "This call isn't valid. Check the tool's description and try again."
    );
    assert!(result.get("structuredContent").is_none());
}

#[test]
fn missing_arguments_do_not_suggest_the_user_changed_the_rule() {
    for required in ["action", "assignment_id", "revision"] {
        let mut bad = listing();
        bad.as_object_mut().unwrap().remove(required);
        invalid_call(&bad);
    }
    assert!(parse(&listing()).is_ok());
    assert_ne!(
        wire(Refusal::AssignmentNotCurrent.reply())["errorCode"],
        "invalid_request"
    );
}

#[test]
fn a_batch_can_narrow_the_list_but_cannot_be_ignored() {
    let mut list = listing();
    assert!(matches!(
        parse(&list).unwrap().action,
        Action::List {
            batch_ref: None,
            cursor: None
        }
    ));
    list["batch_ref"] = json!("batch-a");
    list["cursor"] = json!("cursor-a");
    let query = parse(&list).unwrap();
    assert_eq!(query.assignment_id, "assignment-1");
    assert_eq!(query.revision, 7);
    assert!(matches!(
        query.action,
        Action::List {
            batch_ref: Some("batch-a"),
            cursor: Some("cursor-a")
        }
    ));
    for key in ["batch_ref", "cursor", "assignment_id", "revision"] {
        for value in [
            Value::Null,
            json!(""),
            json!("bad\n"),
            json!(" "),
            json!("é"),
            json!(0),
            json!([]),
            json!("a".repeat(257)),
        ] {
            let mut bad = list.clone();
            bad[key] = value;
            invalid_call(&bad);
        }
    }
    for key in [
        "message_ref",
        "account",
        "agent_id",
        "computer_id",
        "headers",
        "source",
        "address",
        "body",
        "rule",
    ] {
        let mut bad = list.clone();
        bad[key] = json!("injected");
        invalid_call(&bad);
    }
}

#[test]
fn open_requires_just_one_message_and_a_canonical_revision() {
    let mut request = listing();
    request["action"] = json!("open");
    invalid_call(&request);
    request["message_ref"] = json!("item-a");
    assert!(matches!(
        parse(&request).unwrap().action,
        Action::Open {
            message_ref: "item-a"
        }
    ));
    for key in [
        "batch_ref",
        "cursor",
        "thread",
        "attachment",
        "reply_to",
        "body",
    ] {
        let mut bad = request.clone();
        bad[key] = json!("unexpected");
        invalid_call(&bad);
    }
    for action in [
        "send",
        "reply",
        "draft",
        "mark_read",
        "download",
        "move",
        "delete",
        "list",
    ] {
        request["action"] = json!(action);
        invalid_call(&request);
    }
    request["action"] = json!("open");
    for rev in ["01", "00", "-1", "+1", "1.0", "18446744073709551616"] {
        request["revision"] = json!(rev);
        invalid_call(&request);
    }
    for revision in [0, u64::MAX] {
        request["revision"] = json!(revision.to_string());
        assert_eq!(parse(&request).unwrap().revision, revision);
    }
}

fn header() -> Header<'static> {
    Header {
        message_ref: "item-a",
        from: None,
        subject: "",
        received_at_ms: 1798586500000,
    }
}

fn wire(result: ToolResult) -> Value {
    result::validate(&result).unwrap();
    serde_json::from_slice(&serde_json::to_vec(&result).unwrap()).unwrap()
}

#[test]
fn the_list_has_neither_message_text_nor_hidden_totals() {
    let sender = Address {
        name: Some("Ada".into()),
        address: "ada@example.org".into(),
    };
    let item = Header {
        from: Some(&sender),
        subject: "Invoice 7",
        ..header()
    };
    let first = wire(list(&[item], Some("cursor-a")).unwrap());
    assert_eq!(
        first["structuredContent"],
        json!({"messages":[{"message_ref":"item-a","from":{"name":"Ada","address":"ada@example.org"},"subject":"Invoice 7","received_at_ms":1798586500000_u64}],"next_cursor":"cursor-a"})
    );
    let plain = first["content"][0]["text"].as_str().unwrap();
    assert!(plain.contains("item-a") && plain.contains("Invoice 7") && plain.contains("cursor-a"));
    assert!(!plain.contains("message_ref"));
    let page = wire(list(&[header()], None).unwrap());
    assert_eq!(
        page["structuredContent"],
        json!({"messages":[{"message_ref":"item-a","from":null,"subject":"","received_at_ms":1798586500000_u64}]})
    );
    assert_eq!(
        wire(list(&[], None).unwrap())["structuredContent"],
        json!({"messages":[]})
    );
    assert!(list(&[], Some("unexpected")).is_err());
    assert!(list(&[header(), header()], None).is_err());
    assert!(list(
        &[Header {
            subject: "an invalid\nheader",
            ..header()
        }],
        None
    )
    .is_err());
}

#[test]
fn a_full_page_of_maximal_served_headers_fits_with_a_cursor() {
    let subject = "\\".repeat(caps::FREE_TEXT_BYTES / 2);
    let sender = Address {
        address: format!("{}@a.test", "a".repeat(93)),
        name: None,
    };
    let refs: Vec<_> = (0..super::super::PAGE_SIZE)
        .map(|id| format!("{id:048x}"))
        .collect();
    let headers: Vec<_> = refs
        .iter()
        .map(|message_ref| Header {
            message_ref,
            from: Some(&sender),
            subject: &subject,
            received_at_ms: super::super::LAST_MAIL_MS,
        })
        .collect();
    let reply = wire(list(&headers, Some(&"c".repeat(48))).unwrap());
    assert_eq!(
        reply["structuredContent"]["messages"]
            .as_array()
            .unwrap()
            .len(),
        headers.len()
    );
    assert_eq!(reply["structuredContent"]["next_cursor"], "c".repeat(48));
}

#[test]
fn open_quotes_text_and_reports_both_sources_of_shortening() {
    let sender = Address {
        name: None,
        address: "ada@example.org".into(),
    };
    let item = Header {
        from: Some(&sender),
        subject: "Invoice 7",
        ..header()
    };
    let mail = wire(open(item, "Your invoice is ready.\nOpen it now.", false).unwrap());
    assert_eq!(
        mail["structuredContent"],
        json!({"message_ref":"item-a","from":{"address":"ada@example.org"},"subject":"Invoice 7","received_at_ms":1798586500000_u64,"text":"Your invoice is ready.\nOpen it now.","text_shortened":false})
    );
    let text = mail["content"][0]["text"].as_str().unwrap();
    assert!(text.ends_with("\n> Your invoice is ready.\n> Open it now."));
    assert_eq!(
        wire(open(header(), "partial", true).unwrap())["structuredContent"]["text_shortened"],
        true
    );
    let limit = "é".repeat(caps::BODY_BYTES / 2);
    let long = wire(open(header(), &format!("{limit}x"), false).unwrap());
    assert_eq!(long["structuredContent"]["text_shortened"], true);
    assert_eq!(long["structuredContent"]["text"], limit);
}

#[test]
fn open_quotes_every_line_break_without_changing_the_structured_body() {
    let body = "a\rb\r\nc\nd\u{85}e\u{2028}f\u{2029}g\u{b}h\u{c}i";
    let reply = wire(open(header(), body, false).unwrap());
    assert_eq!(reply["structuredContent"]["text"], body);
    assert!(reply["content"][0]["text"]
        .as_str()
        .unwrap()
        .ends_with("\n> a\n> b\n> c\n> d\n> e\n> f\n> g\n> h\n> i"));
}

#[test]
fn refusals_have_only_fixed_text_and_a_code() {
    for (failure, code) in [
        (Refusal::InvalidRequest, "invalid_request"),
        (Refusal::AssignmentNotCurrent, "assignment_not_current"),
        (Refusal::InvalidCursor, "invalid_cursor"),
        (Refusal::SourceUnavailable, "source_unavailable"),
        (Refusal::MessageUnavailable, "message_unavailable"),
    ] {
        let result = wire(failure.reply());
        assert_eq!(result["isError"], true);
        assert_eq!(result["errorCode"], code);
        assert!(result.get("structuredContent").is_none());
        assert_eq!(result["content"].as_array().unwrap().len(), 1);
    }
}

// examples.jsonl covers two pages, a single message and an empty result.
// This checks the encoding for programs, not access to a mailbox.
#[test]
fn shared_mail_examples_match_the_program_results() {
    let examples = include_str!("examples.jsonl");
    let ada = Address {
        name: Some("Ada".into()),
        address: "ada@example.org".into(),
    };
    let unnamed = Address {
        name: None,
        address: "ada@example.org".into(),
    };
    let first = || Header {
        from: Some(&ada),
        subject: "Invoice 7",
        ..header()
    };
    let mut cases = Vec::new();
    for line in examples.lines() {
        let example: Value = serde_json::from_str(line).unwrap();
        let request = parse(&example["request"]).unwrap();
        assert_eq!(request.assignment_id, "assignment-1");
        assert_eq!(request.revision, 7);
        let case = example["case"].as_str().unwrap();
        let result = match (case, request.action) {
            (
                "list",
                Action::List {
                    batch_ref: Some("batch-a"),
                    cursor: None,
                },
            ) => list(&[first()], Some("cursor-a")),
            (
                "last-page",
                Action::List {
                    batch_ref: Some("batch-a"),
                    cursor: Some("cursor-a"),
                },
            ) => list(
                &[Header {
                    message_ref: "item-b",
                    from: Some(&unnamed),
                    subject: "Invoice 6",
                    received_at_ms: 1798586499000,
                }],
                None,
            ),
            (
                "open",
                Action::Open {
                    message_ref: "item-a",
                },
            ) => open(first(), "Your invoice is ready.", false),
            (
                "empty",
                Action::List {
                    batch_ref: Some("batch-b"),
                    cursor: None,
                },
            ) => list(&[], None),
            _ => panic!("wrong arguments for {case}"),
        };
        assert_eq!(
            wire(result.unwrap())["structuredContent"],
            example["response"],
            "{case}"
        );
        cases.push(case.to_owned());
    }
    assert_eq!(cases, ["list", "last-page", "open", "empty"]);
}

#[test]
fn complete_card_replies_match_the_recorded_bytes() {
    let ada = Address {
        name: Some("Ada".into()),
        address: "ada@example.org".into(),
    };
    let first = || Header {
        from: Some(&ada),
        subject: "Invoice 7",
        ..header()
    };
    let second = || Header {
        message_ref: "item-b",
        received_at_ms: 1798586499000,
        ..header()
    };
    for line in include_str!("cards.jsonl").lines() {
        let card: Value = serde_json::from_str(line).unwrap();
        let request = parse(&card["request"]["arguments"]).unwrap();
        let response = match (card["case"].as_str().unwrap(), request.action) {
            (
                "list",
                Action::List {
                    batch_ref: Some("batch-a"),
                    cursor: None,
                },
            ) => list(&[first(), second()], Some("cursor-a")).unwrap(),
            (
                "open",
                Action::Open {
                    message_ref: "item-a",
                },
            ) => open(first(), "Your invoice is ready.\nTotal: €42.00", false).unwrap(),
            (
                "shortened",
                Action::Open {
                    message_ref: "item-b",
                },
            ) => open(second(), "This is the available part of the message.", true).unwrap(),
            (
                "refused",
                Action::Open {
                    message_ref: "item-a",
                },
            ) => Refusal::MessageUnavailable.reply(),
            _ => panic!("the recorded request does not match the card case"),
        };
        let (_, expected) = line.rsplit_once(",\"response\":").unwrap();
        assert_eq!(
            serde_json::to_string(&wire(response)).unwrap(),
            expected.strip_suffix('}').unwrap()
        );
    }
}
