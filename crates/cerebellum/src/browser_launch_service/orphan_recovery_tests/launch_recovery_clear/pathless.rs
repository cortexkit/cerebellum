use super::*;

const HOST: &str = "quarantine-fixture";

struct Holder {
    image: PathBuf,
    profile_argument: Option<OsString>,
}

#[derive(Clone, Default)]
struct HolderTable(Arc<Mutex<Option<Holder>>>);

impl ProcessTable for HolderTable {
    fn this_user(&self) -> Option<u32> {
        Some(501)
    }

    fn process_ids(&self) -> Result<Vec<u32>, Unreadable> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .as_ref()
            .map(|_| PLANTED_PID)
            .into_iter()
            .collect())
    }

    fn users(&self, pid: u32) -> ProcessFact<ProcessUsers> {
        assert_eq!(pid, PLANTED_PID);
        ProcessFact::Read(ProcessUsers {
            uid: 501,
            zombie: false,
        })
    }

    fn arguments(&self, pid: u32) -> ProcessFact<Vec<OsString>> {
        assert_eq!(pid, PLANTED_PID);
        let holder = self.0.lock().unwrap();
        ProcessFact::Read(
            holder
                .as_ref()
                .unwrap()
                .profile_argument
                .iter()
                .cloned()
                .collect(),
        )
    }

    fn executable(&self, pid: u32) -> Result<Option<PathBuf>, Unreadable> {
        assert_eq!(pid, PLANTED_PID);
        Ok(self
            .0
            .lock()
            .unwrap()
            .as_ref()
            .map(|holder| holder.image.clone()))
    }

    fn host_name(&self) -> Option<String> {
        Some(HOST.into())
    }
}

#[tokio::test]
async fn pathless_clear_rechecks_both_kinds_of_browser_hold_after_preview() {
    for (image, names_profile, refusal) in [
        (
            "/fixtures/ChRoMe/helper",
            true,
            ClearRefusal::ProfileInUse { pid: PLANTED_PID },
        ),
        (
            "/fixtures/ChRoMiUm/helper",
            false,
            ClearRefusal::SingletonLockHeld { pid: PLANTED_PID },
        ),
    ] {
        let table = HolderTable::default();
        let fixture = retained_reading(table.clone());
        assert!(fixture.service.recovery.configured_executable.is_none());
        let directory = &fixture.profile_directory.0;
        singleton_lock_to(directory, &format!("{HOST}-{PLANTED_PID}"));
        let (_, ask_id) = fixture.ask().await;
        table.0.lock().unwrap().replace(Holder {
            image: image.into(),
            profile_argument: names_profile
                .then(|| format!("--user-data-dir={}", directory.display()).into()),
        });
        assert_eq!(
            fixture
                .plane
                .profiles
                .launch_recovery_registry()
                .preview(PROJECT, None),
            Err(refusal.clone())
        );
        assert_eq!(
            fixture
                .plane
                .profiles
                .settle_launch_recovery_clear(&ask_id, Some(&clear()))
                .await,
            ClearSettlement::Failed(ClearFailure::Refused(refusal))
        );
        fixture.assert_still_held(
            RecoveryPendingReason::AttestationUntrusted,
            "after-clear-refusal",
        );
    }
}

#[tokio::test]
async fn pathless_clear_can_release_a_lock_from_a_dead_or_non_browser_pid() {
    for holder in [
        None,
        Some(Holder {
            image: "/fixtures/editor/process".into(),
            profile_argument: None,
        }),
    ] {
        let table = HolderTable::default();
        *table.0.lock().unwrap() = holder;
        let fixture = retained_reading(table);
        singleton_lock_to(
            &fixture.profile_directory.0,
            &format!("{HOST}-{PLANTED_PID}"),
        );
        let (_, ask_id) = fixture.ask().await;
        assert_eq!(
            fixture
                .plane
                .profiles
                .settle_launch_recovery_clear(&ask_id, Some(&clear()))
                .await,
            ClearSettlement::Cleared { sequence: SEQUENCE }
        );
        assert!(!fixture.record_is_active());
        assert_eq!(lock_count(&fixture.root), 0);
    }
}
