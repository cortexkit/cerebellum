use super::*;
use sha2::{Digest, Sha256};
use std::fs;
use std::sync::atomic::AtomicU64;

const NOW: u64 = 1_000_000_000;
const DELIVERY: &str = "unrelated-delivery";
const FLOOR: &[u8] = include_bytes!("../vectors/private-content-marks-v4/format-floor.json");
const V4: [&[u8]; 2] = [
    include_bytes!("../vectors/private-content-marks-v4/v4-populated.json"),
    include_bytes!("../vectors/private-content-marks-v4/v4-empty.json"),
];

fn floor_at(version: u64) -> Value {
    json!({"version":1,"floors":{"private-content-marks":version}})
}

fn clean() -> Value {
    json!({"private_content":false,"sources":[]})
}

fn closed() -> Value {
    json!({"private_content":true,"sources":ALL_SOURCES})
}

fn desktop_mark() -> Value {
    json!({"private_content":true,"sources":["desktop_app"]})
}

fn seed(bytes: &[u8], floor: &[u8]) -> (Scratch, Planes) {
    let scratch = Scratch::new();
    let path = scratch.path();
    let floor_path = path.with_file_name("format-floor.json");
    fs::write(&path, bytes).unwrap();
    fs::write(&floor_path, floor).unwrap();
    assert!(!marker(&scratch).exists());

    let mut store = PrivateContent::open_at(path.clone(), NOW);
    store.set_write_deadline(HANG_GUARD);
    store.set_delivery_clock(Arc::new(AtomicU64::new(NOW)));
    assert_eq!(store.health(), "loaded");
    assert!(marker(&scratch).is_file());
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert_eq!(fs::read(floor_path).unwrap(), floor);

    let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
    planes.private_content = Arc::new(store);
    (scratch, planes)
}

async fn deliver(planes: &Planes, stamp: &ScopeStamp, attributed: bool) {
    let mut stamp = stamp.clone();
    if !attributed {
        stamp.attributes.agent_id = None;
    }
    let facts = facts("prefrontal").with_scope(Some(stamp));
    reply(
        planes,
        &facts,
        ReplyPlane::DesktopApp,
        json!({"state_text":"fixture delivery"}),
    )
    .await;
    assert_eq!(planes.private_content.health(), "loaded");
}

fn reload(scratch: &Scratch, planes: &Planes) -> PrivateContent {
    planes.private_content.shut_down_cleanly_at(NOW);
    assert!(!marker(scratch).exists(), "the delivery must reach disk");
    let reopened = PrivateContent::open_at(scratch.path(), NOW);
    assert_eq!(reopened.health(), "loaded");
    reopened
}

#[test]
fn rollback_vector_checksums_are_pinned() {
    let dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/private-content-marks-v4");
    let mut files: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    files.sort_unstable();
    assert_eq!(files.len(), 6);
    let actual: String = files
        .iter()
        .map(|path| {
            format!(
                "{:x}  {}\n",
                Sha256::digest(fs::read(path).unwrap()),
                path.file_name().unwrap().to_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        actual,
        include_str!("../vectors/private-content-marks-v4/SHA256SUMS")
    );
}

#[tokio::test]
async fn v4_vectors_keep_their_format_and_rows_after_an_unrelated_delivery() {
    for bytes in V4 {
        let (scratch, planes) = seed(bytes, FLOOR);
        let stamp = head_stamp(DELIVERY, FIXTURE_AGENT);
        assert_eq!(planes.private_content.answer_exact_at(&stamp, NOW), clean());
        deliver(&planes, &stamp, true).await;

        let mut saved = scratch.document();
        let rows = saved["sessions"].as_array_mut().unwrap();
        let new_row = rows.iter().position(|row| row["ref"] == DELIVERY).unwrap();
        assert_eq!(
            rows.remove(new_row),
            json!({"owner":"prefrontal","ref":DELIVERY,"scope_epoch":1,"retention":"head",
                "marks":{"desktop_app":{"at_ms":NOW,"agent_id":FIXTURE_AGENT}},"vetoes":[]})
        );
        assert_eq!(saved, serde_json::from_slice::<Value>(bytes).unwrap());
        assert_eq!(
            fs::read(scratch.path().with_file_name("format-floor.json")).unwrap(),
            FLOOR
        );
        // The wire query uses wall time, so run it only after checking that
        // the fixture's run rows were still live at the fixed delivery time.
        assert_eq!(query_scopes(&planes, &stamp, None).await, desktop_mark());
        assert_eq!(
            reload(&scratch, &planes).answer_exact_at(&stamp, NOW),
            desktop_mark()
        );
    }
}

#[tokio::test]
async fn identical_v3_mark_still_needs_a_v4_row_and_remains_a_legacy_veto() {
    let legacy = json!({"desktop_app":{"at_ms":NOW,"agent_id":FIXTURE_AGENT}});
    let original = json!({"version":3,"heads":{"same":legacy},"runs":{}}).to_string();
    let floor = floor_at(3).to_string();
    let (scratch, planes) = seed(original.as_bytes(), floor.as_bytes());
    let stamp = head_stamp("same", FIXTURE_AGENT);
    assert_eq!(
        planes.private_content.answer_exact_at(&stamp, NOW),
        closed()
    );

    deliver(&planes, &stamp, true).await;
    let saved = scratch.document();
    assert_eq!(saved["version"], 4);
    assert_eq!(saved["heads"], json!({"same":legacy}));
    assert_eq!(saved["runs"], json!({}));
    assert_eq!(
        saved["sessions"],
        json!([{"owner":"prefrontal","ref":"same","scope_epoch":1,"retention":"head",
            "marks":legacy,"vetoes":[]}])
    );

    let restarted = reload(&scratch, &planes);
    assert_eq!(restarted.answer_exact_at(&stamp, NOW), closed());
    assert_eq!(scratch.document(), saved);
}

#[tokio::test]
async fn legacy_vectors_remain_legacy_when_an_unrelated_delivery_raises_the_floor() {
    let vectors: [&[u8]; 3] = [
        include_bytes!("../vectors/private-content-marks-v4/v1-control.json"),
        include_bytes!("../vectors/private-content-marks-v4/v2-control.json"),
        include_bytes!("../vectors/private-content-marks-v4/v3-control.json"),
    ];
    for (bytes, (version, legacy_ref)) in
        vectors
            .into_iter()
            .zip([(1, "legacy-v1"), (2, "legacy-v2"), (3, "legacy-v3")])
    {
        let floor = floor_at(version).to_string();
        let (scratch, planes) = seed(bytes, floor.as_bytes());
        let prior = head_stamp(legacy_ref, FIXTURE_AGENT);
        let mut prior_next_epoch = prior.clone();
        prior_next_epoch.scope_epoch += 1;
        let delivery = head_stamp(DELIVERY, FIXTURE_AGENT);
        let mut next_epoch = delivery.clone();
        next_epoch.scope_epoch += 1;

        let store = &planes.private_content;
        assert_eq!(store.answer_exact_at(&prior, NOW), closed());
        assert_eq!(store.answer_exact_at(&prior_next_epoch, NOW), closed());
        assert_eq!(store.answer_exact_at(&delivery, NOW), clean());
        // Even an unknown-attribution exact delivery requires v4.
        let attributed = version == 3;
        deliver(&planes, &delivery, attributed).await;
        let (mark, exact_answer) = if attributed {
            (
                json!({"at_ms":NOW,"agent_id":FIXTURE_AGENT}),
                desktop_mark(),
            )
        } else {
            (json!(NOW), closed())
        };
        assert_eq!(store.answer_exact_at(&delivery, NOW), exact_answer);
        assert_eq!(store.answer_exact_at(&next_epoch, NOW), clean());

        let restarted = reload(&scratch, &planes);
        assert_eq!(restarted.answer_exact_at(&prior, NOW), closed());
        assert_eq!(restarted.answer_exact_at(&prior_next_epoch, NOW), closed());
        assert_eq!(
            restarted.answer_exact_at(&next_epoch, NOW),
            clean(),
            "the exact mark must not apply to a different epoch after restart"
        );
        assert_eq!(restarted.answer_exact_at(&delivery, NOW), exact_answer);

        let mut expected: Value = serde_json::from_slice(bytes).unwrap();
        if version == 1 {
            expected = json!({"version":2,"heads":expected["scopes"],"runs":{}});
        }
        expected["version"] = json!(4);
        expected["sessions"] = json!([{
            "owner":"prefrontal","ref":DELIVERY,"scope_epoch":1,"retention":"head",
            "marks":{"desktop_app":mark},"vetoes":[]
        }]);
        assert_eq!(scratch.document(), expected);
        let floor = fs::read(scratch.path().with_file_name("format-floor.json")).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&floor).unwrap(),
            floor_at(4)
        );
    }
}
