use std::{fs, io, path::Path, time::Duration};

use serde_json::Value;

pub(super) fn read(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

pub(super) fn was_rewritten(saved: &Value) -> bool {
    // The launcher seeds exactly two top-level fields in the fresh fixture.
    saved.as_object().is_some_and(|fields| fields.len() > 2)
}

pub(super) async fn wait_for_rewrite(path: &Path, budget: Duration) -> Option<Value> {
    tokio::time::timeout(budget, async {
        loop {
            if let Some(saved) = read(path).ok().filter(was_rewritten) {
                return saved;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .ok()
}

#[tokio::test(start_paused = true)]
async fn waits_for_chromes_deferred_preferences_rewrite() {
    let home = super::TestHome::new();
    let path = home.0.join("Preferences");
    fs::write(
        &path,
        r#"{"credentials_enable_service":false,"profile":{"password_manager_enabled":false}}"#,
    )
    .unwrap();

    let (observed, ()) = tokio::join!(
        biased;
        wait_for_rewrite(&path, Duration::from_secs(1)),
        async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            fs::write(
                &path,
                r#"{"credentials_enable_service":false,"profile":{"password_manager_enabled":false},"browser":{}}"#,
            )
            .unwrap();
        }
    );
    assert_eq!(observed, Some(read(&path).unwrap()));
}
