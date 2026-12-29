use crate::computer_grants::tests::accessibility_switch::admit_app_with_failed_switch;
use serde_json::json;

#[tokio::test]
async fn a_failed_switch_keeps_the_grant_and_explains_what_to_do() {
    let admission = admit_app_with_failed_switch().await;
    let mut reply = json!({"outcome": "completed"});
    crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut reply);
    assert!(reply["remedy"].as_str().unwrap().contains("gsettings set"));
}
