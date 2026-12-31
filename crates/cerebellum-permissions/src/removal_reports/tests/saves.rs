use super::*;
use crate::cingulate_client::{
    live_call::LiveCall,
    route::{BoxFuture, CingulateOpener},
};

const SAVE_FILE: &str = "removal-reports/save-presses.json";

fn press(now: u64, rows: SaveRows) -> SavePress {
    SavePress::new(
        "agent-cedar",
        SavePressed::Changed,
        By {
            place: Some(Place::ThisComputer),
            device: None,
            verified: true,
        },
        now,
        rows,
    )
    .unwrap()
}

fn swap(now: u64) -> SavePress {
    let rows = vec![("calendar".into(), "Calendar: 1 calendar".into())];
    press(
        now,
        SaveRows {
            given: rows.clone(),
            removed: rows,
        },
    )
}

#[tokio::test]
async fn a_lost_reply_to_one_half_retries_only_that_half_after_restart() {
    let home = ScratchDir::new("save-history-lost-reply");
    let reports = Reports::at(home.path());
    let press = swap(NOW);
    let given = press.params(Half::Given).unwrap();
    let removed = press.params(Half::Removed).unwrap();
    reports.presses.append(press, NOW);
    let (peer, desk) = script(Some(true));
    peer.report_features(Some(CingulateFeatures {
        history_given: Some(true),
        history_removals: Some(true),
        ..Default::default()
    }));
    peer.then(
        PERMISSIONS_REPORT_GIVEN,
        Reply::Result(json!({"recorded":true})),
    )
    .then(PERMISSIONS_REPORT_REMOVED, Reply::Transport)
    .then(
        PERMISSIONS_REPORT_REMOVED,
        Reply::Result(json!({"recorded":true})),
    );
    reports.send(&desk, NOW).await;
    let bytes = fs::read(home.join(SAVE_FILE)).unwrap();
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    let entry = &saved["presses"][0];
    assert_eq!(entry["id"], given["id"]);
    assert_eq!(entry["pressed_at_ms"], given["given_at_ms"]);
    assert_eq!(entry["removed"], removed["rows"]);
    assert!(entry.get("given").is_none());
    drop(reports);
    let reopened = Reports::at(home.path());
    reopened.send(&desk, NOW + 1).await;
    assert_eq!(
        peer.calls(),
        [
            (PERMISSIONS_REPORT_GIVEN.into(), given),
            (PERMISSIONS_REPORT_REMOVED.into(), removed.clone()),
            (PERMISSIONS_REPORT_REMOVED.into(), removed),
        ]
    );
    assert!(peer.scopes().is_empty());
    assert!(Reports::at(home.path()).presses.pending(NOW + 1).is_empty());
}

#[tokio::test]
async fn an_unavailable_peer_retains_both_halves_and_an_old_peer_discards_only_given() {
    let home = ScratchDir::new("save-history-old-peer");
    let reports = Reports::at(home.path());
    let press = swap(NOW);
    let removed = press.params(Half::Removed).unwrap();
    reports.presses.append(press, NOW);
    let before = fs::read(home.join(SAVE_FILE)).unwrap();
    let (peer, desk) = script(None);
    reports.send(&desk, NOW).await;
    assert_eq!(peer.opens(), 0);
    assert_eq!(fs::read(home.join(SAVE_FILE)).unwrap(), before);

    // The catalog announced both history capabilities, but the opened route is older.
    let (older, _) = script(Some(true));
    older.report_features(Some(CingulateFeatures {
        history_given: Some(false),
        history_removals: Some(true),
        ..Default::default()
    }));
    older.then(PERMISSIONS_REPORT_REMOVED, Reply::Transport);
    let changed = ConsentDesk::new(Arc::new(ChangedPeer(older.clone())));
    reports.send(&changed, NOW).await;
    assert_eq!(
        older.calls(),
        [(PERMISSIONS_REPORT_REMOVED.into(), removed.clone())]
    );
    let pending = Reports::at(home.path()).presses.pending(NOW);
    assert_eq!(pending.len(), 1);
    assert!(!pending[0].has(Half::Given));
    assert_eq!(pending[0].params(Half::Removed), Some(removed));
    assert_eq!(
        pending[0].params(Half::Removed).unwrap()["pressed"],
        "ability_changed"
    );
}

struct ChangedPeer(Arc<ScriptedCingulate>);

impl CingulateOpener for ChangedPeer {
    fn open<'a>(
        &'a self,
        live: &'a LiveCall,
    ) -> BoxFuture<'a, Result<Box<dyn CingulateRoute>, CallError>> {
        self.0.open(live)
    }

    fn open_own(&self) -> BoxFuture<'_, Result<Box<dyn CingulateRoute>, CallError>> {
        self.0.open_own()
    }

    fn features(&self) -> BoxFuture<'_, Option<CingulateFeatures>> {
        Box::pin(async {
            Some(CingulateFeatures {
                history_given: Some(true),
                history_removals: Some(true),
                ..Default::default()
            })
        })
    }
}

#[test]
fn the_save_file_evicts_oldest_whole_presses_at_the_byte_bound() {
    let home = ScratchDir::new("save-history-bytes");
    let reports = Reports::at(home.path());
    let rows = (0..64)
        .map(|i| {
            (
                format!("ability-{i}"),
                format!("{}: 1 calendar", "é".repeat(94)).into(),
            )
        })
        .collect::<Vec<_>>();
    let mut ids = Vec::new();
    for i in 0..40 {
        let press = press(
            NOW + i,
            SaveRows {
                given: rows.clone(),
                removed: rows.clone(),
            },
        );
        ids.push(press.id.clone());
        reports.presses.append(press, NOW + i);
    }
    let bytes = fs::read(home.join(SAVE_FILE)).unwrap();
    assert!(bytes.len() <= 1024 * 1024);
    let stored: Value = serde_json::from_slice(&bytes).unwrap();
    let saved = stored["presses"].as_array().unwrap();
    assert!(!saved.is_empty());
    assert!(saved.len() < ids.len());
    assert_eq!(
        saved
            .iter()
            .map(|p| p["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ids[ids.len() - saved.len()..]
    );
    for press in saved {
        assert_eq!(press["given"].as_array().unwrap().len(), 64);
        assert_eq!(press["removed"], press["given"]);
    }
    assert_eq!(
        Reports::at(home.path()).presses.pending(NOW + 39).len(),
        saved.len()
    );
}

#[test]
fn count_age_and_invalid_bytes_apply_to_whole_save_presses() {
    let home = ScratchDir::new("save-history-limits");
    let reports = Reports::at(home.path());
    let old = swap(NOW - AGE);
    let oldest_fresh = swap(NOW - 1);
    let oldest_id = oldest_fresh.id.clone();
    reports.presses.append(oldest_fresh, NOW);
    reports.presses.append(old, NOW);
    for _ in 0..200 {
        reports.presses.append(swap(NOW), NOW);
    }
    let bytes = fs::read(home.join(SAVE_FILE)).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains(&oldest_id));
    let reopened = Reports::at(home.path());
    assert_eq!(reopened.presses.pending(NOW).len(), 200);
    assert!(reopened.presses.pending(NOW + AGE).is_empty());
    fs::write(home.join(SAVE_FILE), vec![b' '; 1024 * 1024 + 1]).unwrap();
    let reopened = Reports::at(home.path());
    assert!(reopened.presses.pending(NOW).is_empty());
    assert!(!home.join(SAVE_FILE).exists());
    assert!(fs::read_dir(home.join("removal-reports"))
        .unwrap()
        .any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("save-presses.corrupt.")
        }));
}
