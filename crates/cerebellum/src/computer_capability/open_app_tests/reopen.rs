use super::*;
use cerebellum_computer::app_state::source::RunningAppInstance;

fn running(desk: &support::Desk, resolved: bool, has_window: bool) -> std::path::PathBuf {
    let mut state = desk.state();
    if resolved {
        state.installed.apps = duplicate_copies();
    }
    let path = state.installed.apps.last().unwrap().path.clone();
    state.running_instances = vec![RunningAppInstance {
        process: support::grant(),
        executable_path: path.join("Contents/MacOS/Safari"),
    }];
    state.opened.has_window = has_window;
    state.reopen = Some(support::ReopenScript::default());
    path
}

#[tokio::test]
async fn running_app_with_a_window_is_not_asked_to_open_one() {
    for resolved in [false, true] {
        let (planes, desk, _) = rig();
        running(&desk, resolved, true);
        let (reply, _) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
        assert_eq!(reply["outcome"], "already_running", "{reply}");
        assert_eq!(reply["has_window"], true, "{reply}");
        let state = desk.state();
        assert!(state.reopen.as_ref().unwrap().requests.is_empty());
        assert!(state.opens.is_empty());
    }
}

#[tokio::test]
async fn running_app_without_a_window_gets_one_nonactivating_request_and_a_wait() {
    for resolved in [false, true] {
        let (planes, desk, _) = rig();
        let path = running(&desk, resolved, false);
        desk.state().reopen.as_mut().unwrap().window_after_polls = Some(1);
        let (reply, _) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
        assert_eq!(reply["outcome"], "already_running", "{reply}");
        assert_eq!(reply["has_window"], true, "{reply}");
        assert_eq!(reply["pid"], support::grant().pid, "{reply}");
        assert!(reply.get("remedy").is_none(), "{reply}");
        let state = desk.state();
        assert_eq!(
            state.reopen.as_ref().unwrap().requests,
            [(path, support::grant(), false)]
        );
        assert!(state.opens.is_empty());
    }
}

#[tokio::test]
async fn a_url_does_not_send_a_separate_window_request() {
    let (planes, desk, _) = rig();
    running(&desk, true, false);
    desk.state().url_schemes = vec!["fixture-page".into()];
    let (reply, _) = wire(
        &planes,
        "open_app",
        json!({"target":"Safari", "url":"fixture-page:settings"}),
    )
    .await;
    assert_eq!(reply["outcome"], "already_running", "{reply}");
    assert!(reply.get("remedy").is_none(), "{reply}");
    let state = desk.state();
    assert_eq!(state.opened_urls, ["fixture-page:settings"]);
    assert!(state.reopen.as_ref().unwrap().requests.is_empty());
}

#[tokio::test]
async fn replaced_process_during_reopen_is_not_reported_as_already_running() {
    for resolved in [false, true] {
        let (planes, desk, _) = rig();
        let path = running(&desk, resolved, false);
        let mut replacement = support::grant();
        replacement
            .process_generation_evidence
            .push_str("-replacement");
        desk.state().reopen.as_mut().unwrap().replacement = Some(replacement);
        let (reply, _) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
        assert_eq!(reply["outcome"], "launch_failed", "{reply}");
        assert!(
            reply["remedy"]
                .as_str()
                .unwrap()
                .contains("running application changed"),
            "{reply}"
        );
        let state = desk.state();
        assert_eq!(
            state.reopen.as_ref().unwrap().requests,
            [(path, support::grant(), false)]
        );
        assert!(state.opens.is_empty());
    }
}

#[tokio::test]
async fn running_app_that_does_not_open_a_window_gives_the_model_a_remedy() {
    let (planes, desk, _) = rig();
    running(&desk, true, false);
    let (reply, _) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    let remedy = "The app is running without a window and didn't open one when asked. Ask the person to open its window.";
    assert_eq!(reply["outcome"], "already_running", "{reply}");
    assert_eq!(reply["has_window"], false, "{reply}");
    assert_eq!(reply["remedy"], remedy, "{reply}");
    assert_eq!(desk.state().reopen.as_ref().unwrap().requests.len(), 1);
    let encoded = crate::tool_result::encode(reply).unwrap();
    let model: Value = serde_json::from_slice(&encoded).unwrap();
    assert!(
        model["content"].as_array().unwrap().iter().any(|block| {
            block["text"]
                .as_str()
                .is_some_and(|text| text.contains(remedy))
        }),
        "{model}"
    );
}

#[tokio::test]
async fn plain_running_app_reopen_wait_does_not_enter_launch_history() {
    let root = std::env::temp_dir().join(format!("ck-reopen-history-{}", std::process::id()));
    let path = root.join("history.json");
    let (planes, desk, _) = rig_with_history(
        false,
        crate::open_app_history::LaunchHistory::at(path.clone()),
    );
    let (cold, _) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(cold["outcome"], "launched", "{cold}");
    flush_history(&planes).await;
    let recorded = std::fs::read(&path).unwrap();

    running(&desk, false, false);
    desk.state().reopen.as_mut().unwrap().window_after_polls = Some(1);
    let (reopened, _) = wire(&planes, "open_app", json!({"target":"Safari"})).await;
    assert_eq!(reopened["outcome"], "already_running", "{reopened}");
    assert_eq!(reopened["has_window"], true, "{reopened}");
    assert!(reopened.get("usual_ready_ms").is_none(), "{reopened}");
    assert!(reopened.get("launch_note").is_none(), "{reopened}");
    flush_history(&planes).await;
    assert_eq!(std::fs::read(&path).unwrap(), recorded);
    std::fs::remove_dir_all(root).unwrap();
}
