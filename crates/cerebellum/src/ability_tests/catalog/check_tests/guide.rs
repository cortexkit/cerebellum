//! Staging refuses a guide that doesn't document the ability, and a catalog
//! namespace that codemode can't use.

use serde_json::json;
use subc_protocol::FrameType;

use super::{Check, Fixture};

async fn refusal(fixture: Fixture) -> serde_json::Value {
    let check = Check::new(vec![fixture.publish()], None, 0).await;
    let (ty, reply) = check.run().await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    assert_eq!(reply["result"]["ok"], false, "{reply}");
    let refusals = reply["result"]["refusals"].as_array().unwrap();
    assert_eq!(refusals.len(), 1, "{reply}");
    let row = refusals[0].clone();
    assert_eq!(row["package"], check.pins[0]["name"], "{row}");
    assert_eq!(row["version"], check.pins[0]["version"], "{row}");
    row
}

#[tokio::test]
async fn check_names_the_operation_a_guide_leaves_out() {
    let mut fixture = Fixture::new();
    fixture.extra[0].1 = b"# Sample ability\n\nReads a sample.\n".to_vec();
    let row = refusal(fixture).await;
    assert_eq!(
        row,
        json!({
            "package": row["package"], "version": row["version"], "code": "package_invalid",
            "message": "/body/capability/guide", "detail": {"missing": "sample.read"},
        })
    );
}

#[tokio::test]
async fn check_names_the_namespace_a_guide_leaves_out() {
    let mut fixture = Fixture::new();
    fixture.ck["body"]["ability"]["namespace"] = json!("planner");
    fixture.extra[0].1 = b"# Sample ability\n\nCall sample.read.\n".to_vec();
    let row = refusal(fixture).await;
    assert_eq!(row["code"], "package_invalid", "{row}");
    assert_eq!(row["message"], "/body/capability/guide", "{row}");
    assert_eq!(row["detail"], json!({"missing": "planner"}), "{row}");
}

#[tokio::test]
async fn check_refuses_an_empty_guide_without_naming_anything() {
    for guide in [&b""[..], b" \n\t\n"] {
        let mut fixture = Fixture::new();
        fixture.extra[0].1 = guide.to_vec();
        let row = refusal(fixture).await;
        assert_eq!(row["code"], "package_invalid", "{row}");
        assert_eq!(row["message"], "/body/capability/guide", "{row}");
        assert!(row.get("detail").is_none(), "{row}");
    }
}

#[tokio::test]
async fn check_refuses_a_namespace_outside_the_catalog_form() {
    for namespace in [
        json!(""),
        json!("Planner"),
        json!("2planner"),
        json!("plan-ner"),
        json!("a".repeat(33)),
        json!("constructor"),
        json!("prototype"),
        json!("then"),
        json!(7),
        json!(null),
    ] {
        let mut fixture = Fixture::new();
        fixture.ck["body"]["ability"]["namespace"] = namespace.clone();
        let row = refusal(fixture).await;
        assert_eq!(row["code"], "package_invalid", "{namespace}: {row}");
        assert_eq!(
            row["message"], "/body/ability/namespace",
            "{namespace}: {row}"
        );
        assert!(row.get("detail").is_none(), "{row}");
    }
}

#[tokio::test]
async fn check_accepts_a_documented_namespace_and_a_version_without_one() {
    let mut named = Fixture::new();
    named.ck["body"]["ability"]["namespace"] = json!("planner_2");
    Check::new(vec![named.publish()], None, 0)
        .await
        .accepted()
        .await;
    // Versions published before the namespace field stay installable.
    Check::new(vec![Fixture::new().publish()], None, 0)
        .await
        .accepted()
        .await;
}
