use super::{call_frame, decode, Check, Fixture, ARCHIVE, CHANNEL, EPOCH};
use cerebellum::control_flags;
use serde_json::{json, Value};
use subc_protocol::{Frame, FrameType};

#[tokio::test]
async fn persona_sample_is_rejected_as_an_unsupported_kind() {
    let sample: Value = serde_json::from_str(include_str!(
        "../../../../test-vectors/catalog-present-deps-v1/persona-present-base.json"
    ))
    .unwrap();
    assert_eq!(sample[0]["case"], "check-child");
    let request = sample[0]["request"].as_str().unwrap();
    let frame = Frame::build(
        FrameType::Request,
        control_flags(),
        CHANNEL,
        EPOCH,
        5,
        request.as_bytes().to_vec(),
    )
    .unwrap();
    let check = Check::new(vec![], None, 0).await;
    let (ty, reply) = decode(call_frame(&check.planes, frame).await);
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "invalid_params");
    assert_eq!(reply["message"], "check requires ability package pins");
    assert!(check.catalog.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn present_ability_dependency_does_not_change_the_review() {
    let mut base = Fixture::new();
    base.ck["name"] = json!("@acme/ability-base");
    base.ability["name"] = base.ck["name"].clone();
    base.ability["title"] = json!("Installed base");
    let mut child = Fixture::new();
    child.ck["requires"]["packages"] = json!({"@acme/ability-base": "=1.0.0"});

    let mut base = base.publish();
    let child = child.publish();
    base.pin["root"] = json!(false);
    base.pin["dependency_of"] = json!([child.pin["name"]]);
    base.pin["status"] = json!("added");
    // Review the same installed bytes and pin, changing only the status on the wire.
    let mut check = Check::new(vec![child, base], None, 0).await;
    let both_added = check.accepted().await;
    assert_eq!(both_added["card_facts"]["abilities"], 2, "{both_added}");
    assert_eq!(
        both_added["package_asks"],
        json!([
            {"package": "@acme/ability-sample", "version": "1.0.0", "asks": true},
            {"package": "@acme/ability-base", "version": "1.0.0", "asks": true},
        ]),
        "{both_added}"
    );
    assert!(both_added.get("facts").is_none(), "{both_added}");

    let base_pin = check.pins.pop().unwrap();
    let child_only = check.accepted().await;
    assert_eq!(child_only["card_facts"]["abilities"], 1, "{child_only}");
    assert_eq!(
        child_only["package_asks"],
        json!([{"package": "@acme/ability-sample", "version": "1.0.0", "asks": true}]),
        "{child_only}"
    );
    check.catalog.requests.lock().unwrap().clear();

    check.pins.push(base_pin);
    check.pins[1]["status"] = json!("present");
    let with_present = check.accepted().await;
    assert_eq!(with_present["card_facts"]["abilities"], 1, "{with_present}");
    assert_eq!(with_present, child_only);
    assert_eq!(
        *check.catalog.requests.lock().unwrap(),
        ["open", "ck.json", ARCHIVE, "ck.json", ARCHIVE]
    );
}

#[tokio::test]
async fn duplicate_added_entries_do_not_duplicate_package_asks() {
    let mut check = Check::new(vec![Fixture::new().publish()], None, 0).await;
    check.pins.push(check.pins[0].clone());
    let reply = check.accepted().await;
    assert_eq!(
        reply["card_facts"]["abilities"], 2,
        "package_asks must not change the existing review: {reply}"
    );
    assert_eq!(
        reply["package_asks"],
        json!([{"package": "@acme/ability-sample", "version": "1.0.0", "asks": true}]),
        "{reply}"
    );
    assert!(reply.get("facts").is_none(), "{reply}");
}

#[tokio::test]
async fn unknown_package_status_is_rejected_before_opening_a_route() {
    let mut check = Check::new(vec![Fixture::new().publish()], None, 0).await;
    check.pins[0]["status"] = json!("unknown");
    let (ty, reply) = check.run().await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "invalid_params");
    assert!(check.catalog.requests.lock().unwrap().is_empty());
}
