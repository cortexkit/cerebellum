use super::*;

#[tokio::test]
async fn zoom_is_accepted_for_dom_full_and_still_refused_for_ax() {
    let plane = BrowserPlane::new();
    let identity = identity();
    plane.open_context(identity.clone()).await.unwrap();
    let (plane_ref, identity_ref) = (&plane, &identity);
    let snapshot = |args: Value| async move {
        plane_ref
            .dispatch(identity_ref, BrowserCapability::Snapshot, &args)
            .await
    };
    let ax = snapshot(json!({"mode":"ax","zoom":"e1"})).await;
    assert_eq!(ax["outcome"], "invalid_request", "{ax}");
    assert_eq!(ax["detail"]["field"], "zoom", "{ax}");
    let filtered = snapshot(json!({"mode":"dom_full","text_filter":"event"})).await;
    assert_eq!(filtered["detail"]["field"], "text_filter", "{filtered}");
    assert!(
        filtered["remedy"]
            .as_str()
            .unwrap_or_default()
            .contains("not accepted in dom_full"),
        "{filtered}"
    );
    // Past argument parsing, the request fails only for want of a browser.
    let dom = snapshot(json!({"mode":"dom_full","zoom":"e1"})).await;
    assert_eq!(dom["outcome"], "no_session", "{dom}");
}
