use super::*;

#[tokio::test]
async fn credential_payment_typing_refuses_and_normal_typing_uses_background_focus() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let password = reference(&snapshot, "Password");
    let (refused, _) = fixture.call(1, json!({"browser":"user","action":"type","tab":tab,"ref":password,"text":"do not persist this"}), "allow_30m").await;
    assert_eq!(
        refused["detail"]["reason_code"], "credential_field",
        "{refused}"
    );
    assert!(fixture.state.lock().unwrap().inputs.is_empty());
    let text = reference(&snapshot, "Message");
    let (typed, _) = fixture.call(1, json!({"browser":"user","action":"type","tab":tab,"ref":text,"text":"do not persist this","clear_first":true}), "allow_30m").await;
    assert_eq!(typed["outcome"], "ok", "{typed}");
    let log = fixture.planes.activity_lines_for_test();
    assert!(log.contains("\"what\":\"browser.type\""));
    for private in ["do not persist this", "secret-value", "/private"] {
        let planted = json!({"page": private}).to_string();
        assert!(planted.contains(private));
        assert!(!log.contains(private), "{log}");
    }
    assert!(fixture
        .state
        .lock()
        .unwrap()
        .commands
        .iter()
        .flat_map(|plan| plan["commands"].as_array().into_iter().flatten())
        .any(|command| command["method"] == "Emulation.setFocusEmulationEnabled"));
}
