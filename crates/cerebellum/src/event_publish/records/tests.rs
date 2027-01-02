use cortexkit_role_tool_display::DisplayKind;
use cortexkit_test_support::ScratchDir;

use super::*;

fn write(key: &str) -> (String, Vec<u8>) {
    let write = DisplayWrite::new(
        subc_protocol::Principal::Reserved {
            module_id: "thalamus-harness".into(),
        },
        key,
        DisplayKind::Record,
        "served-pin",
        json!({"outcome":"success", "plane":"browser", "action":"status", "durationMs":12, "queuedMs":0})
            .as_object().unwrap().clone(),
    );
    (
        display_identity(&write).unwrap(),
        serde_json::to_vec(&write).unwrap(),
    )
}

fn insert(records: &mut Records, key: &str, gauges: &Gauges) -> (String, bool) {
    let (id, bytes) = write(key);
    let now = records.now();
    let stored = records.insert(id.clone(), bytes, now, gauges).unwrap();
    (id, stored)
}

fn read(records: &mut Records, id: &str, gauges: &Gauges) -> Option<Vec<u8>> {
    records.read(id, records.now(), gauges)
}

#[cfg(unix)]
#[test]
fn failed_module_parent_sync_prevents_first_display_record() {
    use cerebellum_core::private_fs::{create_dir, durable_directory_test::with_failed_sync};

    let scratch = ScratchDir::new("display-parent-sync");
    let cortexkit = scratch.path().join("cortexkit");
    create_dir(&cortexkit).unwrap();
    let module = cortexkit.join("cerebellum");
    let directory = module.join("display-records");
    let gauges = Gauges::default();
    let mut records = Records::open(directory.clone(), &gauges);
    let (id, bytes) = write("first");
    let now = records.now();
    let error = with_failed_sync(&cortexkit, || {
        records.insert(id.clone(), bytes.clone(), now, &gauges)
    })
    .expect_err("a display record must not be stored if cortexkit cannot sync");
    assert_eq!(error.to_string(), "injected directory sync failure");
    assert!(!module.exists(), "a retry must not reuse the unsynced root");
    assert!(read(&mut records, &id, &gauges).is_none());

    assert!(records
        .insert(id.clone(), bytes.clone(), now, &gauges)
        .unwrap());
    let mut restarted = Records::open(directory, &gauges);
    assert_eq!(read(&mut restarted, &id, &gauges), Some(bytes));
}

#[tokio::test(start_paused = true)]
async fn confirmed_display_record_expires_ten_minutes_after_confirmation_across_restart() {
    let scratch = ScratchDir::new("display-confirmed-retention");
    let directory = scratch.path().join("display-records");
    let gauges = Gauges::default();
    let mut records = Records::open(directory.clone(), &gauges);
    let (id, stored) = insert(&mut records, "confirmed", &gauges);
    assert!(stored);
    tokio::time::advance(Duration::from_secs(15 * 60)).await;
    assert!(
        read(&mut records, &id, &gauges).is_some(),
        "read after a 15 minute outage"
    );
    records.confirm_read(&id, records.now(), &gauges).unwrap();
    let now = records.now();
    drop(records);
    let mut restarted = Records::open_at(directory, &gauges, now);
    tokio::time::advance(Duration::from_millis(CONFIRMED_MS - 1)).await;
    assert!(read(&mut restarted, &id, &gauges).is_some());
    assert!(
        insert(&mut restarted, "confirmed", &gauges).1,
        "a duplicate write preserves the first confirmation"
    );
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(read(&mut restarted, &id, &gauges).is_none());
    assert!(!restarted.path(&id).unwrap().exists());
    assert_eq!(gauges.display_held.load(Relaxed), 0);
}

#[tokio::test(start_paused = true)]
async fn unread_display_record_expires_after_twenty_four_hours() {
    let scratch = ScratchDir::new("display-unread-retention");
    let gauges = Gauges::default();
    let mut records = Records::open(scratch.path().join("display-records"), &gauges);
    let (id, stored) = insert(&mut records, "unread", &gauges);
    assert!(stored);
    tokio::time::advance(Duration::from_millis(UNREAD_MS - 1)).await;
    records.expire(records.now(), &gauges).unwrap();
    assert!(records.path(&id).unwrap().is_file());
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(read(&mut records, &id, &gauges).is_none());
    assert!(!records.path(&id).unwrap().exists());
}

#[tokio::test(start_paused = true)]
async fn disk_count_and_byte_bounds_preserve_protected_records() {
    let scratch = ScratchDir::new("display-disk-capacity");
    let sample_size = HEADER_BYTES + write("a").1.len();
    for (index, max_count, max_bytes) in [(1, 1, 2 * sample_size), (2, 2, sample_size)] {
        let gauges = Gauges::default();
        let directory = scratch.path().join(index.to_string());
        let mut records = Records {
            directory: Some(directory.clone()),
            ..Records::with_limits(max_count, max_bytes)
        };
        let (a, stored) = insert(&mut records, "a", &gauges);
        assert!(stored);
        tokio::time::advance(Duration::from_millis(UNREAD_MS - 1)).await;
        let (b, stored) = insert(&mut records, "b", &gauges);
        assert!(!stored);
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
        assert_eq!(
            fs::metadata(records.path(&a).unwrap()).unwrap().len(),
            sample_size as u64
        );
        assert!(!records.path(&b).unwrap().exists());
        assert!(read(&mut records, &a, &gauges).is_some());
        records.confirm_read(&a, records.now(), &gauges).unwrap();
        tokio::time::advance(Duration::from_millis(CONFIRMED_MS - 1)).await;
        assert!(
            !insert(&mut records, "b", &gauges).1,
            "read record remains protected"
        );
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(insert(&mut records, "b", &gauges).1);
        assert!(!records.path(&a).unwrap().exists());
        assert!(records.path(&b).unwrap().is_file());
    }
}

#[test]
fn startup_skips_invalid_display_files_and_loads_healthy_neighbor() {
    let scratch = ScratchDir::new("display-damaged-startup");
    let directory = scratch.path().join("display-records");
    let gauges = Gauges::default();
    assert!(!directory.exists(), "opening the store does not create it");
    let mut records = Records::open(directory.clone(), &gauges);
    assert!(!directory.exists());
    let (damaged, stored) = insert(&mut records, "damaged", &gauges);
    assert!(stored);
    let (invalid, stored) = insert(&mut records, "invalid-envelope", &gauges);
    assert!(stored);
    let (healthy, stored) = insert(&mut records, "healthy", &gauges);
    assert!(stored);
    fs::write(records.path(&damaged).unwrap(), b"torn record").unwrap();
    let invalid_path = records.path(&invalid).unwrap();
    let mut contents = fs::read(&invalid_path).unwrap();
    assert_eq!(contents.pop(), Some(b'}'));
    contents.extend_from_slice(br#", "unexpected": "must not be sent"}"#);
    fs::write(invalid_path, contents).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(records.path(&healthy).unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    drop(records);
    let mut loaded = Records::open(directory, &gauges);
    assert_eq!(gauges.display_damaged.load(Relaxed), 1);
    assert_eq!(gauges.display_loaded.load(Relaxed), 1);
    assert_eq!(gauges.display_held.load(Relaxed), 2);
    assert!(read(&mut loaded, &damaged, &gauges).is_none());
    assert!(read(&mut loaded, &invalid, &gauges).is_none());
    assert_eq!(
        read(&mut loaded, &healthy, &gauges),
        Some(write("healthy").1)
    );
}

#[test]
fn indexed_display_records_are_read_from_disk_and_damage_retires_them() {
    let scratch = ScratchDir::new("display-damaged-on-read");
    let gauges = Gauges::default();
    let mut records = Records::open(scratch.path().join("display-records"), &gauges);
    let (missing, true) = insert(&mut records, "missing", &gauges) else {
        panic!("insert")
    };
    let (changed, true) = insert(&mut records, "changed", &gauges) else {
        panic!("insert")
    };
    let (healthy, true) = insert(&mut records, "healthy", &gauges) else {
        panic!("insert")
    };

    let missing_path = records.path(&missing).unwrap();
    fs::remove_file(&missing_path).unwrap();
    let changed_path = records.path(&changed).unwrap();
    let mut encoded = fs::read(&changed_path).unwrap();
    let different_time = records.entries[changed.as_str()].written - 1;
    encoded[..8].copy_from_slice(&different_time.to_le_bytes());
    fs::write(&changed_path, encoded).unwrap();

    records
        .confirm_read(&missing, records.now(), &gauges)
        .unwrap();
    assert!(read(&mut records, &missing, &gauges).is_none());
    assert!(read(&mut records, &changed, &gauges).is_none());
    assert!(!missing_path.exists() && !changed_path.exists());
    assert_eq!(
        read(&mut records, &healthy, &gauges),
        Some(write("healthy").1)
    );
    assert_eq!(gauges.display_damaged.load(Relaxed), 2);
    assert_eq!(gauges.display_held.load(Relaxed), 1);
    assert_eq!(records.deadlines.len(), 1);
}

#[test]
fn a_newer_display_file_is_kept_until_expiry_and_cannot_be_overwritten() {
    let scratch = ScratchDir::new("display-newer-startup");
    let directory = scratch.path().join("display-records");
    let gauges = Gauges::default();
    let mut records = Records::open(directory.clone(), &gauges);
    let (id, stored) = insert(&mut records, "newer", &gauges);
    assert!(stored);
    let path = records.path(&id).unwrap();
    let mut bytes = fs::read(&path).unwrap();
    assert_eq!(bytes.pop(), Some(b'}'));
    bytes.extend_from_slice(br#", "new_member": 1}"#);
    fs::write(&path, &bytes).unwrap();
    let now = 2 * UNREAD_MS;
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + Duration::from_millis(now))
        .unwrap();
    let (_, next) = write("another");
    let size = HEADER_BYTES + next.len();
    let mut loaded = Records {
        max_bytes: bytes.len() + size,
        ..Records::open_at(directory, &gauges, now)
    };
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert!(loaded.read(&id, now, &gauges).is_none());
    let duplicate = loaded
        .insert(id, write("newer").1, now, &gauges)
        .unwrap_err();
    assert_eq!(duplicate.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert!(insert(&mut loaded, "another", &gauges).1);
    assert!(!insert(&mut loaded, "third", &gauges).1);
    loaded.expire(now + UNREAD_MS, &gauges).unwrap();
    assert!(!path.exists());
}
