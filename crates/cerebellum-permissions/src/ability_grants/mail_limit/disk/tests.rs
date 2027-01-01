use std::{fs, num::NonZeroU64, sync::Arc};

use cortexkit_test_support::ScratchDir;

use super::*;
use crate::ability_grants::{mail_limit::Permit, GuardRefusal, InvocationGuard};

const A: &str = "synthetic-a";
const B: &str = "synthetic-b";
const FLOOR: &[u8] = br#"{"version":1,"floors":{"mail-restriction":1}}"#;
const MISSING: &str = "ability_mail_limit_unknown";
const LIMITED: &str = "ability_mail_limited";

struct Rig(ScratchDir);

impl Rig {
    fn new() -> Self {
        Self(ScratchDir::new("mail-disk"))
    }

    fn open(&self) -> AbilityGrants {
        let store = AbilityGrants::at_data_home(self.0.path(), Some("synthetic-machine".into()));
        store.check_mail_files().unwrap();
        store.mail_call_records_opened(true).unwrap();
        store
    }

    fn tree(&self) -> PathBuf {
        format_floor::module_directory(self.0.path()).join(MAIL_RESTRICTIONS_TREE)
    }

    fn floor(&self) -> PathBuf {
        self.tree().join(format_floor::FORMAT_FLOOR_FILE)
    }
    fn limits(&self) -> PathBuf {
        self.tree().join(limits_file::FILE)
    }

    fn seed(&self, floor: Option<&[u8]>, rows: Option<&[Decision]>) {
        fs::create_dir_all(self.tree()).unwrap();
        if let Some(floor) = floor {
            fs::write(self.floor(), floor).unwrap();
        }
        if let Some(rows) = rows {
            self.foreign(rows);
        }
    }

    fn foreign(&self, rows: &[Decision]) {
        fs::write(self.limits(), limits_file::encode(rows.to_vec()).unwrap()).unwrap();
    }

    #[track_caller]
    fn rows(&self) -> Vec<Decision> {
        let found = limits_file::read(self.0.path());
        let FileState::Valid(rows) = found else {
            panic!("the Mail limits were not readable: {found:?}");
        };
        rows
    }
}

fn row(owner: &str, revision: u64, restricted: bool) -> Decision {
    Decision {
        agent_id: owner.into(),
        restriction_revision: NonZeroU64::new(revision).unwrap(),
        restricted,
    }
}

fn limited(store: &AbilityGrants, owner: &str, revision: u64) {
    store
        .observe_mail_limit(owner, NonZeroU64::new(revision).unwrap())
        .unwrap();
}

fn confirmable(store: &AbilityGrants, expected: &Decision) -> bool {
    store
        .lock()
        .unwrap()
        .mail
        .locally_confirmable(&expected.agent_id, applied(expected))
}

fn bind(store: &Arc<AbilityGrants>, owner: &str) -> Result<Arc<InvocationGuard>, GuardRefusal> {
    let (row, version) = super::super::tests::row(owner, true);
    let stamp = store.snapshot(owner, &row.ability).unwrap().stamp;
    InvocationGuard::bind(store, &row, stamp, version, None, None)
}

fn responses(store: &Arc<AbilityGrants>, other: Option<GuardRefusal>) {
    let denied = bind(store, A).err().unwrap();
    assert_eq!(denied.code(), LIMITED);
    assert_eq!(bind(store, B).err(), other);
    if let Some(refusal) = other {
        assert_eq!(refusal.code(), MISSING);
    }
}

const UNKNOWN: GuardRefusal = GuardRefusal::MailLimitUnknown { retryable: true };
const HARD: GuardRefusal = GuardRefusal::MailLimitUnknown { retryable: false };

#[test]
fn d1_and_d5_uncached_floor_must_be_effective_and_keeps_unrelated_entries() {
    let rig = Rig::new();
    let a = row(A, 1, true);
    rig.seed(Some(FLOOR), Some(std::slice::from_ref(&a)));
    let store = Arc::new(rig.open());
    store.enable_unrestricted_mail_fixture(B);
    store.persist_mail_decisions(None, &[]).unwrap();
    assert!(confirmable(&store, &a));
    responses(&store, None);

    for (bytes, missing_entry, newer) in [
        (None, true, false),
        (
            Some(br#"{"version":1,"floors":{}}"#.as_slice()),
            true,
            false,
        ),
        (
            Some(br#"{"version":1,"floors":{"unrelated":7}}"#.as_slice()),
            true,
            false,
        ),
        (Some(b"{}".as_slice()), false, false),
        (
            Some(br#"{"version":1,"floors":{"mail-restriction":0}}"#.as_slice()),
            false,
            false,
        ),
        (
            Some(br#"{"version":1,"floors":{"mail-restriction":-1}}"#.as_slice()),
            false,
            false,
        ),
        (
            Some(br#"{"version":1,"floors":{"mail-restriction":true}}"#.as_slice()),
            false,
            false,
        ),
        (
            Some(br#"{"version":1,"floors":{"mail-restriction":2}}"#.as_slice()),
            false,
            true,
        ),
    ] {
        if let Some(bytes) = bytes {
            fs::write(rig.floor(), bytes).unwrap();
        } else {
            fs::remove_file(rig.floor()).unwrap();
        }
        store.check_mail_files().unwrap();
        responses(&store, Some(if missing_entry { UNKNOWN } else { HARD }));
        assert!(!confirmable(&store, &a));
        store.persist_mail_decisions(None, &[]).unwrap();
        if missing_entry {
            let floors = format_floor::read_floors(&rig.floor()).unwrap();
            assert_eq!(floors.get("mail-restriction"), Some(&1));
            if bytes.is_some_and(|bytes| bytes.windows(9).any(|window| window == b"unrelated")) {
                assert_eq!(floors.get("unrelated"), Some(&7));
            }
        } else {
            assert_eq!(fs::read(rig.floor()).unwrap(), bytes.unwrap());
            assert_eq!(
                store.mail_disk_fault(),
                Some(if newer {
                    Fault::Newer(Kind::Floor)
                } else {
                    Fault::Damaged(Kind::Floor)
                })
            );
            fs::write(rig.floor(), FLOOR).unwrap();
            store.check_mail_files().unwrap();
            assert_eq!(store.mail_disk_fault(), None);
            store.persist_mail_decisions(None, &[]).unwrap();
        }
        responses(&store, None);
        assert!(confirmable(&store, &a));
    }
}

#[test]
fn d2_a_waiting_delivery_keeps_a_proof_for_an_unrelated_proven_write() {
    let rig = Rig::new();
    let store = Arc::new(rig.open());
    for owner in [A, B] {
        store.enable_unrestricted_mail_fixture(owner);
    }
    let signal = Arc::new(tokio::sync::Notify::new());
    let (call_a, call_b) = {
        let mut state = store.lock().unwrap();
        (
            state
                .mail
                .entry_permit(A)
                .and_then(|permit| state.mail.admit(permit, &signal))
                .unwrap(),
            state
                .mail
                .entry_permit(B)
                .and_then(|permit| state.mail.admit(permit, &signal))
                .unwrap(),
        )
    };
    for after_write in [false, true] {
        if after_write {
            store.persist_mail_decisions(None, &[]).unwrap();
        } else {
            limited(&store, A, 1);
        }
        assert_eq!(
            store.try_mail_release(&call_a, call_a.permit(), "synthetic-result", |_| panic!(
                "ended proof enqueued"
            )),
            Err(GuardRefusal::MailLimited)
        );
        assert_eq!(
            store
                .try_mail_release(&call_b, call_b.permit(), "synthetic-result", |frame| frame
                    .ok())
                .unwrap(),
            Some(Some("synthetic-result"))
        );
    }
    let before = call_b.permit().disk.clone();
    fs::remove_file(rig.limits()).unwrap();
    store.check_mail_files().unwrap();
    assert!(before.is_some());
    assert_eq!(
        store.try_mail_release(&call_b, call_b.permit(), "synthetic-result", |_| panic!(
            "closed disk proof enqueued"
        )),
        Err(UNKNOWN)
    );
}

#[test]
fn d3_floor_both_files_and_whole_tree_are_repaired_in_process() {
    let rig = Rig::new();
    let store = Arc::new(rig.open());
    store.enable_unrestricted_mail_fixture(B);
    let a = row(A, 1, true);
    limited(&store, A, 1);
    store.persist_mail_decisions(None, &[]).unwrap();
    for remove in 0..3 {
        match remove {
            0 => fs::remove_file(rig.floor()).unwrap(),
            1 => {
                fs::remove_file(rig.floor()).unwrap();
                fs::remove_file(rig.limits()).unwrap();
            }
            _ => fs::remove_dir_all(rig.tree()).unwrap(),
        }
        store.check_mail_files().unwrap();
        responses(&store, Some(UNKNOWN));
        assert!(!confirmable(&store, &a));
        store
            .persist_mail_decisions(
                Some(Rebuild {
                    observations: 0,
                    rows: std::slice::from_ref(&a),
                }),
                &[],
            )
            .unwrap();
        assert_eq!(rig.rows().as_slice(), std::slice::from_ref(&a));
        responses(&store, None);
    }
}

#[test]
fn d8_incomplete_first_publications_do_not_create_authority_after_restart() {
    let rig = Rig::new();
    let a = row(A, 1, true);
    let b = row(B, 1, true);
    rig.seed(Some(FLOOR), None);
    for _ in 0..2 {
        let store = Arc::new(rig.open());
        store.enable_unrestricted_mail_fixture(B);
        limited(&store, A, 1);
        store
            .persist_mail_decisions(
                Some(Rebuild {
                    observations: 0,
                    rows: &[],
                }),
                &[],
            )
            .unwrap();
        responses(&store, Some(UNKNOWN));
        assert!(!rig.limits().exists());
        assert!(!confirmable(&store, &a));
    }
    rig.foreign(std::slice::from_ref(&a));
    let store = Arc::new(rig.open());
    store.enable_unrestricted_mail_fixture(B);
    responses(&store, Some(UNKNOWN));
    assert!(!confirmable(&store, &a));
    assert!(!confirmable(&store, &b));
    limited(&store, B, 1);
    store.persist_mail_decisions(None, &[]).unwrap();
    assert_eq!(rig.rows(), [a.clone(), b.clone()]);
    assert!(confirmable(&store, &a) && confirmable(&store, &b));
}

fn inject(store: &AbilityGrants, fault: Option<TestFault>) {
    *store.mail_disk.as_ref().unwrap().fault.lock().unwrap() = fault;
}

#[test]
fn d9_first_writer_exception_ends_when_the_floor_tree_or_limits_is_replaced() {
    for loss in [
        "identical-floor",
        "identical-tree",
        "empty-tree",
        "proven-limits",
    ] {
        let rig = Rig::new();
        let store = Arc::new(rig.open());
        store.enable_unrestricted_mail_fixture(B);
        limited(&store, A, 1);
        inject(&store, Some(TestFault::BeforeLimits));
        assert!(store.persist_mail_decisions(None, &[]).is_err());
        assert!(!rig.limits().exists());
        responses(&store, None);
        let bytes = fs::read(rig.floor()).unwrap();
        match loss {
            "identical-floor" => {
                fs::remove_file(rig.floor()).unwrap();
                fs::write(rig.floor(), bytes).unwrap();
            }
            "identical-tree" | "empty-tree" => {
                fs::remove_dir_all(rig.tree()).unwrap();
                if loss == "identical-tree" {
                    rig.seed(Some(&bytes), None);
                }
            }
            _ => {
                inject(&store, None);
                store.persist_mail_decisions(None, &[]).unwrap();
                assert!(confirmable(&store, &row(A, 1, true)));
                fs::remove_file(rig.limits()).unwrap();
            }
        }
        store.check_mail_files().unwrap();
        responses(&store, Some(UNKNOWN));
        assert!(!confirmable(&store, &row(A, 1, true)));
    }
}

#[test]
fn d9_a_foreign_floor_never_becomes_the_first_writers_floor() {
    let rig = Rig::new();
    let store = Arc::new(rig.open());
    store.enable_unrestricted_mail_fixture(B);
    rig.seed(Some(FLOOR), None);
    limited(&store, A, 1);
    for _ in 0..2 {
        store.check_mail_files().unwrap();
        responses(&store, Some(UNKNOWN));
        store.persist_mail_decisions(None, &[]).unwrap();
        assert!(!rig.limits().exists());
    }
}

#[test]
fn d10_sync_failure_with_readable_bytes_never_confirms_the_new_row() {
    for kind in [Kind::Floor, Kind::Limits] {
        let rig = Rig::new();
        let store = Arc::new(rig.open());
        let a = row(A, 1, true);
        let b = row(B, 1, true);
        limited(&store, A, 1);
        inject(&store, Some(TestFault::Sync(kind)));
        for _ in 0..2 {
            assert!(store.persist_mail_decisions(None, &[]).is_err());
            assert_eq!(
                format_floor::read_mail_restriction_floor(rig.0.path()),
                Ok(Some(1))
            );
            assert_eq!(rig.limits().exists(), kind == Kind::Limits);
            assert!(!confirmable(&store, &a));
        }
        limited(&store, B, 1);
        inject(&store, None);
        store.persist_mail_decisions(None, &[]).unwrap();
        assert_eq!(rig.rows(), [a.clone(), b.clone()]);
        assert!(confirmable(&store, &a) && confirmable(&store, &b));
    }
}

fn stage(store: &AbilityGrants, row: Decision) -> Lift {
    store.lock().unwrap().mail.stage_lift(row).unwrap()
}

#[test]
fn d11_a_failed_or_invalidated_lift_is_not_applied_in_this_process() {
    for invalidate in [false, true] {
        let rig = Rig::new();
        let store = Arc::new(rig.open());
        limited(&store, A, 1);
        store.persist_mail_decisions(None, &[]).unwrap();
        let false_four = row(A, 4, false);
        let lift = stage(&store, false_four.clone());
        if invalidate {
            let store = Arc::clone(&store);
            let disk = store.mail_disk.as_ref().unwrap();
            let invalidated = Arc::clone(&store);
            *disk.after_sync.lock().unwrap() = Some(Box::new(move || {
                invalidated.lock().unwrap().mail.observations += 1
            }));
        } else {
            inject(&store, Some(TestFault::Sync(Kind::Limits)));
        }
        assert_eq!(
            store.persist_mail_decisions(None, &[lift]).is_ok(),
            invalidate
        );
        assert_eq!(rig.rows().as_slice(), std::slice::from_ref(&false_four));
        assert_eq!(bind(&store, A).err(), Some(GuardRefusal::MailLimited));
        assert!(!confirmable(&store, &false_four));
        {
            let reopened = Arc::new(rig.open());
            assert_eq!(bind(&reopened, A).err(), Some(UNKNOWN));
            assert_eq!(
                reopened.lock().unwrap().mail.owners[A].applied,
                Some(applied(&false_four))
            );
        }

        let true_three = row(A, 3, true);
        limited(&store, A, 3);
        assert_eq!(bind(&store, A).err(), Some(GuardRefusal::MailLimited));
        inject(&store, None);
        store.persist_mail_decisions(None, &[]).unwrap();
        assert_eq!(rig.rows().as_slice(), std::slice::from_ref(&true_three));
        assert_eq!(store.lock().unwrap().mail.owners[A].highest, 4);
        assert!(!confirmable(&store, &true_three));
        assert_eq!(
            bind(&Arc::new(rig.open()), A).err(),
            Some(GuardRefusal::MailLimited)
        );
    }
}

#[test]
fn a_lift_keeps_the_writer_turn_through_publication_or_abandonment() {
    use std::{sync::mpsc, thread, time::Duration};

    for remove in [false, true] {
        let rig = Rig::new();
        let store = Arc::new(rig.open());
        limited(&store, A, 1);
        store.persist_mail_decisions(None, &[]).unwrap();
        let lifted = row(A, 2, false);
        let lift = stage(&store, lifted.clone());
        let (ready, paused) = mpsc::sync_channel(0);
        let (resume, wait) = mpsc::sync_channel(0);
        let disk = store.mail_disk.as_ref().unwrap();
        *disk.after_sync.lock().unwrap() = Some(Box::new(move || {
            ready.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
        }));
        let writer = Arc::clone(&store);
        let thread = thread::spawn(move || writer.persist_mail_decisions(None, &[lift]));
        paused.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(disk.writer.try_lock().is_err());
        assert_eq!(rig.rows().as_slice(), std::slice::from_ref(&lifted));
        assert_eq!(bind(&store, A).err(), Some(GuardRefusal::MailLimited));
        assert!(!confirmable(&store, &lifted));
        limited(&store, B, 1);
        assert_eq!(bind(&store, B).err(), Some(GuardRefusal::MailLimited));
        if remove {
            fs::remove_file(rig.limits()).unwrap();
            store.check_mail_files().unwrap();
        }
        resume.send(()).unwrap();
        thread.join().unwrap().unwrap();
        if remove {
            assert_eq!(bind(&store, A).err(), Some(GuardRefusal::MailLimited));
            assert!(!confirmable(&store, &lifted));
            assert!(!rig.limits().exists());
        } else {
            assert!(confirmable(&store, &lifted));
            store.persist_mail_decisions(None, &[]).unwrap();
            assert_eq!(rig.rows(), [lifted, row(B, 1, true)]);
        }
    }
}

#[test]
fn d12_disk_table_gives_limited_priority_and_never_repairs_damaged_or_newer_files() {
    for (floor, limits, expected) in [
        (None, None, UNKNOWN),
        (Some(FLOOR), None, UNKNOWN),
        (None, Some(b"damaged".as_slice()), HARD),
        (Some(FLOOR), Some(b"damaged".as_slice()), HARD),
        (Some(b"damaged".as_slice()), None, HARD),
        (
            Some(b"damaged".as_slice()),
            Some(b"damaged".as_slice()),
            HARD,
        ),
        (
            Some(b"damaged".as_slice()),
            Some(br#"{"version":2}"#.as_slice()),
            HARD,
        ),
        (Some(FLOOR), Some(br#"{"version":2}"#.as_slice()), HARD),
    ] {
        let rig = Rig::new();
        let store = Arc::new(rig.open());
        store.enable_unrestricted_mail_fixture(B);
        let a = row(A, 1, true);
        limited(&store, A, 1);
        store.persist_mail_decisions(None, &[]).unwrap();
        responses(&store, None);
        fs::remove_dir_all(rig.tree()).unwrap();
        rig.seed(floor, None);
        if let Some(bytes) = limits {
            fs::write(rig.limits(), bytes).unwrap();
        }
        store.check_mail_files().unwrap();
        responses(&store, Some(expected));
        assert!(!confirmable(&store, &a));
        store.persist_mail_decisions(None, &[]).unwrap();
        assert_eq!(fs::read(rig.floor()).ok().as_deref(), floor);
        assert_eq!(fs::read(rig.limits()).ok().as_deref(), limits);
        if expected == HARD {
            store
                .persist_mail_decisions(
                    Some(Rebuild {
                        observations: 0,
                        rows: &[a],
                    }),
                    &[],
                )
                .unwrap();
            assert_eq!(fs::read(rig.floor()).ok().as_deref(), floor);
            assert_eq!(fs::read(rig.limits()).ok().as_deref(), limits);
        }
    }
}

#[test]
fn d12_rebuild_writes_ready_lifts_without_waiting_for_other_false_rows() {
    const C: &str = "synthetic-c";
    const D: &str = "synthetic-d";
    const E: &str = "synthetic-e";
    let rig = Rig::new();
    let old = [row(B, 1, true), row(C, 1, true), row(D, 2, false)];
    rig.seed(Some(FLOOR), Some(&old));
    let store = Arc::new(rig.open());
    store.persist_mail_decisions(None, &[]).unwrap();
    let native = store.lock().unwrap().mail.owners[D].generation.hold();
    fs::remove_file(rig.limits()).unwrap();
    store.check_mail_files().unwrap();
    let a = row(A, 1, true);
    let b = row(B, 2, false);
    let d = row(D, 3, false);
    let inventory = [
        a.clone(),
        b.clone(),
        row(C, 2, false),
        d.clone(),
        row(E, 2, false),
    ];
    store
        .persist_mail_decisions(
            Some(Rebuild {
                observations: 0,
                rows: &inventory,
            }),
            &[stage(&store, b.clone()), stage(&store, d.clone())],
        )
        .unwrap();
    assert_eq!(
        rig.rows(),
        [a.clone(), b.clone(), old[1].clone(), old[2].clone()]
    );
    assert!(confirmable(&store, &a) && confirmable(&store, &b));
    assert!(
        !confirmable(&store, &old[1]) && !confirmable(&store, &old[2]) && !confirmable(&store, &d)
    );
    let permit = {
        let state = store.lock().unwrap();
        let owner = &state.mail.owners[B];
        // The synthetic inventory and live answers agree on B's revision.
        // The file alone does not construct a permit.
        Permit {
            owner: B.into(),
            residence_revision: 0,
            restriction_revision: 2,
            retirement: owner.retirement,
            decision_generation: owner.decision_generation,
            generation: Arc::clone(&owner.generation),
            disk: state.mail.disk.proof(B),
            watch: None,
            offline: false,
        }
    };
    assert!(store.lock().unwrap().mail.hold(B, &permit).is_ok());
    let reopened = Arc::new(rig.open());
    assert_eq!(bind(&reopened, C).err(), Some(GuardRefusal::MailLimited));
    assert_eq!(bind(&reopened, D).err(), Some(UNKNOWN));
    assert_eq!(bind(&reopened, E).err(), Some(UNKNOWN));
    drop(reopened);
    drop(native);
    store
        .persist_mail_decisions(None, &[stage(&store, d.clone())])
        .unwrap();
    assert_eq!(rig.rows(), [a, b, old[1].clone(), d]);
}

#[test]
fn d15_foreign_rows_can_only_restrict_and_raise_highest_seen() {
    let rig = Rig::new();
    let store = Arc::new(rig.open());
    let a = row(A, 3, true);
    let c = row("synthetic-c", 2, true);
    store.enable_unrestricted_mail_fixture(B);
    limited(&store, A, 3);
    store.persist_mail_decisions(None, &[]).unwrap();
    for foreign in [vec![c.clone()], vec![row(A, 5, false), c.clone()]] {
        rig.foreign(&foreign);
        store.check_mail_files().unwrap();
        responses(&store, Some(UNKNOWN));
        assert_eq!(
            bind(&store, &c.agent_id).err(),
            Some(GuardRefusal::MailLimited)
        );
        assert!(!confirmable(&store, &a));
        store.persist_mail_decisions(None, &[]).unwrap();
        responses(&store, None);
        assert_eq!(rig.rows(), [a.clone(), c.clone()]);
        assert_eq!(confirmable(&store, &a), foreign.len() == 1);
    }
    let reopened = rig.open();
    assert_eq!(reopened.lock().unwrap().mail.owners[A].highest, 3);
}

#[test]
fn d15_a_foreign_false_only_file_needs_a_qualifying_rebuild() {
    let rig = Rig::new();
    let store = Arc::new(rig.open());
    store.enable_unrestricted_mail_fixture(B);
    let foreign = [row(A, 5, false)];
    rig.seed(Some(FLOOR), Some(&foreign));
    store.check_mail_files().unwrap();
    assert_eq!(bind(&store, A).err(), Some(UNKNOWN));
    assert_eq!(bind(&store, B).err(), Some(UNKNOWN));
    assert!(!confirmable(&store, &foreign[0]));
    store
        .persist_mail_decisions(
            Some(Rebuild {
                observations: 0,
                rows: &[],
            }),
            &[],
        )
        .unwrap();
    assert_eq!(rig.rows(), foreign);
    fs::remove_file(rig.limits()).unwrap();
    let reopened = Arc::new(rig.open());
    reopened.enable_unrestricted_mail_fixture(B);
    reopened.persist_mail_decisions(None, &[]).unwrap();
    assert!(!rig.limits().exists());
    assert_eq!(bind(&reopened, B).err(), Some(UNKNOWN));
    // Windows replaces no file that a second program has open.
    drop(reopened);
    store
        .persist_mail_decisions(
            Some(Rebuild {
                observations: 0,
                rows: &foreign,
            }),
            &[],
        )
        .unwrap();
    assert!(rig.rows().is_empty());
    assert_eq!(bind(&store, B).err(), None);
    assert_eq!(bind(&store, A).err(), Some(UNKNOWN));
}

#[test]
fn d15_a_foreign_empty_publication_without_a_floor_still_needs_a_rebuild() {
    let rig = Rig::new();
    let store = Arc::new(rig.open());
    store.enable_unrestricted_mail_fixture(B);
    rig.seed(None, Some(&[]));
    store.check_mail_files().unwrap();
    store.persist_mail_decisions(None, &[]).unwrap();
    assert!(!rig.floor().exists());
    assert_eq!(bind(&store, B).err(), Some(UNKNOWN));
    let inventory = [row(A, 5, false)];
    let foreign_id = store
        .lock()
        .unwrap()
        .mail
        .disk
        .snapshot
        .as_ref()
        .unwrap()
        .identity(Kind::Limits)
        .unwrap()
        .clone();
    store
        .persist_mail_decisions(
            Some(Rebuild {
                observations: 0,
                rows: &inventory,
            }),
            &[],
        )
        .unwrap();
    assert!(rig.rows().is_empty());
    assert!(store
        .lock()
        .unwrap()
        .mail
        .disk
        .snapshot
        .as_ref()
        .unwrap()
        .identity(Kind::Limits)
        .is_some_and(|id| id != &foreign_id));
    assert_eq!(bind(&store, B).err(), None);
}

#[cfg(unix)]
#[test]
fn d6_running_store_rejects_links_without_reading_or_repairing_their_targets() {
    use std::os::unix::fs::symlink;

    for kind in [Kind::Tree, Kind::Floor, Kind::Limits] {
        for dangling in [false, true] {
            let rig = Rig::new();
            let outside = Rig::new();
            let outside_row = row(B, 9, true);
            if !dangling {
                outside.seed(Some(FLOOR), Some(std::slice::from_ref(&outside_row)));
            }
            let store = Arc::new(rig.open());
            store.enable_unrestricted_mail_fixture(B);
            let a = row(A, 1, true);
            limited(&store, A, 1);
            store.persist_mail_decisions(None, &[]).unwrap();
            let target = match kind {
                Kind::Tree => {
                    fs::remove_dir_all(rig.tree()).unwrap();
                    outside.tree()
                }
                Kind::Floor => {
                    fs::remove_file(rig.floor()).unwrap();
                    outside.floor()
                }
                Kind::Limits => {
                    fs::remove_file(rig.limits()).unwrap();
                    outside.limits()
                }
            };
            let link = match kind {
                Kind::Tree => rig.tree(),
                Kind::Floor => rig.floor(),
                Kind::Limits => rig.limits(),
            };
            symlink(&target, &link).unwrap();
            store.check_mail_files().unwrap();
            responses(&store, Some(HARD));
            assert!(!confirmable(&store, &a));
            assert_eq!(store.mail_disk_fault(), Some(Fault::Damaged(kind)));
            store
                .persist_mail_decisions(
                    Some(Rebuild {
                        observations: 0,
                        rows: &[a],
                    }),
                    &[],
                )
                .unwrap();
            assert_eq!(fs::read_link(link).unwrap(), target);
            if dangling {
                assert!(!target.exists());
            } else {
                assert_eq!(outside.rows(), [outside_row]);
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn d6_the_disk_owner_can_write_through_a_linked_data_home() {
    let rig = Rig::new();
    let outside = Rig::new();
    let linked_home = outside.0.path().join("linked-home");
    std::os::unix::fs::symlink(rig.0.path(), &linked_home).unwrap();
    let store = AbilityGrants::at_data_home(&linked_home, None);
    store.check_mail_files().unwrap();
    store.mail_call_records_opened(true).unwrap();
    limited(&store, A, 1);
    store.persist_mail_decisions(None, &[]).unwrap();
    let a = row(A, 1, true);
    assert_eq!(rig.rows().as_slice(), std::slice::from_ref(&a));
    assert!(confirmable(&store, &a));
}

#[cfg(windows)]
#[test]
fn d10_windows_reopens_the_floor_and_limits_after_three_replacements() {
    let rig = Rig::new();
    let store = Arc::new(rig.open());
    let mut previous = (None, None);
    for revision in 1..=3 {
        limited(&store, A, revision);
        store.persist_mail_decisions(None, &[]).unwrap();
        let state = store.lock().unwrap();
        let snapshot = state.mail.disk.snapshot.as_ref().unwrap();
        let floor = snapshot.identity(Kind::Floor).cloned();
        let limits = snapshot.identity(Kind::Limits).cloned();
        assert!(floor.is_some() && limits.is_some() && floor != previous.0 && limits != previous.1);
        previous = (floor, limits);
    }
    assert_eq!(rig.rows(), [row(A, 3, true)]);
    assert_eq!(
        bind(&Arc::new(rig.open()), A).err(),
        Some(GuardRefusal::MailLimited)
    );
}
