use super::super::{
    Begin, CallRecords, CallScope, InMemoryCallRecordStorage, ScopeIdentity, MAX_RECORDS,
};
use super::*;
use crate::journal::call_records::CallRecordStorage;
use cortexkit_test_support::ScratchDir;
use std::path::PathBuf;

const MARKER: &[u8] = b"{\"format\":\"call-records\",\"version\":7}\n";
const ROW: &str = "{ \"principal\":\"direct\",\"call_key\":\"old\",\"scope\":null,\"state\":\"started\",\"outcome\":null,\"refusal_reason\":null,\"effect_status\":null,\"posts_returned\":null,\"started_at_ms\":10,\"settled_at_ms\":null }\n";

struct Disk(ScratchDir);

impl Disk {
    fn new() -> Self {
        Self(ScratchDir::new("local-call-records"))
    }

    fn root(&self) -> PathBuf {
        format_floor::module_directory(self.0.path())
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root().join(relative)
    }

    fn legacy(&self) -> PathBuf {
        self.path("journal").join(CALL_RECORD_FILE)
    }

    fn active(&self) -> PathBuf {
        self.path(CALLS_TREE).join(CALL_RECORD_FILE)
    }

    fn start(&self) -> Location {
        prepare(self.0.path())
    }

    fn write(&self, path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
}

fn open(location: Location) -> CallRecords {
    CallRecords::open_prepared_in_test(location, 30)
}

fn assert_unavailable(location: Location) {
    assert!(matches!(
        open(location).begin("direct", "new", "c", 30),
        Begin::Unavailable(_)
    ));
}

#[test]
fn startup_table_prefers_local_records_and_never_treats_damage_as_absence() {
    for version in 1..=6 {
        let disk = Disk::new();
        let old = [header(version).as_slice(), ROW.as_bytes(), b"\xf0\x9f"].concat();
        disk.write(&disk.legacy(), &old);
        assert!(disk.start().is_ok(), "legacy version {version}");
        assert_eq!(
            fs::read(disk.active()).unwrap(),
            [MARKER, ROW.as_bytes()].concat()
        );
        assert_eq!(fs::read(disk.legacy()).unwrap(), MARKER);
    }

    for restored in [
        None,
        Some(MARKER),
        Some(b"damaged journal\n".as_slice()),
        Some(header(99).as_slice()),
    ] {
        let disk = Disk::new();
        let active = [MARKER, ROW.as_bytes()].concat();
        disk.write(&disk.active(), &active);
        if let Some(bytes) = restored {
            disk.write(&disk.legacy(), bytes);
        }
        assert!(disk.start().is_ok());
        assert_eq!(fs::read(disk.active()).unwrap(), active);
        assert_eq!(fs::read(disk.legacy()).unwrap(), MARKER);
    }

    for marked in [false, true] {
        let disk = Disk::new();
        if marked {
            disk.write(&disk.legacy(), MARKER);
        }
        assert!(disk.start().is_ok());
        assert_eq!(fs::read(disk.active()).unwrap(), MARKER);
        assert_eq!(fs::read(disk.legacy()).unwrap(), MARKER);
        assert_eq!(
            format_floor::read_floors(&disk.path("calls/format-floor.json")).unwrap()
                ["call-records"],
            7
        );
        fs::remove_file(disk.active()).unwrap();
        let location = disk.start();
        assert!(matches!(location, Err(CallRecordError::MissingHistory)));
        assert_unavailable(location);
        assert!(!disk.active().exists());
    }

    for corrupt in [
        b"".as_slice(),
        b"incomplete header",
        b"bad complete row\n",
        header(8).as_slice(),
    ] {
        let disk = Disk::new();
        disk.write(&disk.legacy(), corrupt);
        assert_unavailable(disk.start());
        assert!(!disk.active().exists());
        assert_eq!(fs::read(disk.legacy()).unwrap(), corrupt);

        disk.write(&disk.active(), corrupt);
        disk.write(&disk.legacy(), &header(6));
        assert_unavailable(disk.start());
        assert_eq!(fs::read(disk.legacy()).unwrap(), header(6));
        assert_eq!(fs::read(disk.active()).unwrap(), corrupt);
    }

    for relative in [
        "calls",
        "calls/format-floor.json",
        "calls/call_records.jsonl",
        "journal/call_records.jsonl",
    ] {
        let disk = Disk::new();
        if relative == "calls" {
            disk.write(&disk.path(relative), b"not a directory");
        } else {
            fs::create_dir_all(disk.path(relative)).unwrap();
        }
        assert_unavailable(disk.start());
        assert!(disk.path(relative).exists());
    }
}

#[cfg(unix)]
#[test]
fn links_in_either_tree_are_not_missing() {
    use std::os::unix::fs::symlink;
    for relative in [
        "calls",
        "calls/format-floor.json",
        "calls/call_records.jsonl",
        "journal",
        "journal/call_records.jsonl",
    ] {
        let disk = Disk::new();
        let link = disk.path(relative);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(disk.path("missing-target"), &link).unwrap();
        assert_unavailable(disk.start());
        assert!(fs::symlink_metadata(link).unwrap().is_symlink());
    }
}

#[test]
fn every_interrupted_step_resumes_without_losing_or_doubling_rows() {
    let steps = [
        Step::Directory,
        Step::Floor,
        Step::Active,
        Step::Readback,
        Step::Marker,
    ];
    for (index, stop) in steps.into_iter().enumerate() {
        let disk = Disk::new();
        let old = [header(6).as_slice(), ROW.as_bytes()].concat();
        disk.write(&disk.legacy(), &old);
        let mut observed = Vec::new();
        let interrupted = prepare_at(&disk.root(), |step| {
            observed.push(step);
            if step == stop {
                return Err(CallRecordError::WriteFailed("interrupted".into()));
            }
            Ok(())
        });
        assert_eq!(observed, steps[..=index]);
        assert_unavailable(interrupted);
        assert_eq!(disk.path("calls/format-floor.json").exists(), index >= 1);
        assert_eq!(disk.active().exists(), index >= 2);
        assert_eq!(
            fs::read(disk.legacy()).unwrap(),
            if stop == Step::Marker { MARKER } else { &old }
        );
        let recovered = disk.start().unwrap();
        assert_eq!(
            fs::read(disk.active()).unwrap(),
            [MARKER, ROW.as_bytes()].concat()
        );
        assert_eq!(fs::read(disk.legacy()).unwrap(), MARKER);
        let reopened = open(Ok(recovered));
        assert!(matches!(
            reopened.begin("direct", "old", "c", 31),
            Begin::OutcomeUnknown
        ));
    }
}

#[test]
fn a_surviving_marker_protects_an_interrupted_empty_start_until_the_floor_exists() {
    let steps = [Step::Directory, Step::Active, Step::Readback, Step::Floor];
    for (index, stop) in steps.into_iter().enumerate() {
        let disk = Disk::new();
        disk.write(&disk.legacy(), MARKER);
        let mut observed = Vec::new();
        let interrupted = prepare_at(&disk.root(), |step| {
            observed.push(step);
            if step == stop {
                return Err(CallRecordError::WriteFailed("interrupted".into()));
            }
            Ok(())
        });
        assert_eq!(observed, steps[..=index]);
        assert_unavailable(interrupted);
        assert_eq!(
            disk.path("calls/format-floor.json").exists(),
            stop == Step::Floor
        );
        assert_eq!(disk.active().exists(), stop != Step::Directory);
        assert_eq!(fs::read(disk.legacy()).unwrap(), MARKER);
        assert!(disk.start().is_ok());
        assert_eq!(fs::read(disk.active()).unwrap(), MARKER);
        assert_eq!(
            format_floor::read_floors(&disk.path("calls/format-floor.json")).unwrap()
                ["call-records"],
            7
        );
    }
}

#[test]
fn lost_replies_do_not_repeat_through_journal_restore_undo_and_restart() {
    let disk = Disk::new();
    let older_journal = disk.path("backup-journal");
    disk.write(&older_journal.join(CALL_RECORD_FILE), &header(6));
    let calls = open(disk.start());
    let mut effects = std::collections::BTreeMap::new();
    let mut attempt =
        |calls: &CallRecords, key: &'static str| match calls.begin("direct", key, "c", 30) {
            Begin::Execute(_) => {
                *effects.entry(key).or_insert(0) += 1;
                true
            }
            Begin::OutcomeUnknown => false,
            other => panic!("unexpected call result: {other:?}"),
        };
    assert!(attempt(&calls, "before-restore"));
    drop(calls); // The caller lost the reply after the action.

    fs::rename(disk.path("journal"), disk.path("undo-journal")).unwrap();
    fs::rename(&older_journal, disk.path("journal")).unwrap();
    let restored = open(disk.start());
    assert!(!attempt(&restored, "before-restore"));
    assert!(attempt(&restored, "before-undo"));
    drop(restored);

    fs::rename(disk.path("journal"), &older_journal).unwrap();
    fs::rename(disk.path("undo-journal"), disk.path("journal")).unwrap();
    let undone = open(disk.start());
    assert!(!attempt(&undone, "before-restore"));
    assert!(!attempt(&undone, "before-undo"));
    drop(undone);

    let restarted = open(disk.start());
    assert!(!attempt(&restarted, "before-restore"));
    assert!(!attempt(&restarted, "before-undo"));
    assert!(attempt(&restarted, "new-key"));
    assert_eq!(
        effects,
        [("before-restore", 1), ("before-undo", 1), ("new-key", 1)].into()
    );
    let another_scope = ScopeIdentity {
        owner: "direct".into(),
        reference: "unrelated-scope".into(),
        scope_epoch: 1,
    };
    assert!(matches!(
        restarted.begin_tool(
            "direct",
            "before-restore",
            "c",
            CallScope::RunnerHead(another_scope),
            cerebellum_core::journal::CallOriginRecord::Absent,
            31,
            None,
        ),
        Begin::ScopeMismatch
    ));
    assert!(matches!(
        restarted.begin("reserved:prefrontal", "before-restore", "c", 31),
        Begin::Execute(_)
    ));
}

#[test]
fn move_keeps_twenty_thousand_complete_rows_byte_for_byte_including_held_calls() {
    let disk = Disk::new();
    let storage = InMemoryCallRecordStorage::new();
    let calls = CallRecords::open(Box::new(storage.clone()), 1);
    let scope = ScopeIdentity {
        owner: "direct".into(),
        reference: "scope".into(),
        scope_epoch: 1,
    };
    assert!(matches!(
        calls.begin_scoped("direct", "consent", "c", Some(scope.clone()), 2),
        Begin::Execute(_)
    ));
    calls.hold_consent("direct", "consent", "ask", 3).unwrap();
    assert!(matches!(
        calls.begin_scoped("direct", "handoff", "c", Some(scope.clone()), 4),
        Begin::Execute(_)
    ));
    calls
        .hold_handoff("direct", "handoff", "c", scope, "https://example.com", 5)
        .unwrap();
    let bytes = storage.load().unwrap().unwrap();
    let held = parse_active(&bytes)
        .unwrap()
        .into_iter()
        .filter(|row| row.handoff.is_some())
        .collect::<Vec<_>>();
    assert_eq!(held.len(), 2);
    let mut rows = Vec::new();
    for row in held {
        rows.extend(super::super::line(&row).unwrap());
    }
    for i in 2..MAX_RECORDS {
        rows.extend(ROW.replace("\"old\"", &format!("\"row-{i}\"")).as_bytes());
    }
    let old = [header(6).as_slice(), &rows, b"{\"torn\":\"\xf0"].concat();
    disk.write(&disk.legacy(), &old);
    assert!(disk.start().is_ok());
    let image = fs::read(disk.active()).unwrap();
    assert_eq!(image, [MARKER, &rows].concat());
    assert_eq!(parse_active(&image).unwrap().len(), MAX_RECORDS);
}

#[test]
#[ignore = "helper: driven by scripts/test-local-call-records-undo.py with the historical reader"]
fn move_for_the_historical_reader_trial() {
    let data_home = PathBuf::from(std::env::var_os("CALL_UNDO_FIXTURE").expect("scratch fixture"));
    let temp = fs::canonicalize(std::env::temp_dir()).unwrap();
    let data_home = fs::canonicalize(data_home).unwrap();
    assert!(data_home.starts_with(temp));
    assert_eq!(
        fs::read(data_home.join("this-is-a-test")).unwrap(),
        b"local-call-records-undo"
    );
    let calls = open(prepare(&data_home));
    assert!(matches!(
        calls.begin("direct", "historical-key", "c", 30),
        Begin::OutcomeUnknown
    ));
}
