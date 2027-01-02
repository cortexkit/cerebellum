//! This is a separate test binary because it replaces the global allocator with a counting one.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
use std::sync::Arc;

use cerebellum::browser_launch::{
    AuthorizedLaunchIntent, BrowserProcessGeneration, DurableLaunchJournal,
    ExecutableIdentityChain, ExecutableIdentityCheckpoints, ExecutableIdentityClaim,
    ExecutableIdentityRecord, LaunchAttestationRecord, LaunchGenerationRecord, LaunchJournalPort,
    LaunchProfile, LaunchProfileIdentity, LaunchRouteIdentity, VerifiedExecutableIdentity,
    VerifiedLaunchVector,
};
use cerebellum::browser_launch_service::launch_journal_config;
use cerebellum::browser_session::BrowserSessionTerminalOutcome;
use cerebellum::journal::call_records::{
    CallRecord, CallRecords, CallState, FilesystemCallRecordStorage, ScopeIdentity,
    CALL_RECORD_FILE,
};
use cerebellum::{HealthState, JournalPersistence, Planes};
use cerebellum_core::format_floor::FormatFloor;
use cerebellum_core::identity::{ProfileDisposition, SessionKind};
use cerebellum_core::journal::{FilesystemJournalStorage, InMemoryJournalStorage, JournalStorage};
use cortexkit_test_support::ScratchDir;

struct Counting;

static LIVE: AtomicIsize = AtomicIsize::new(0);

#[global_allocator]
static ALLOCATOR: Counting = Counting;

// Every operation delegates the pointer and layout unchanged to System. The
// counters account only for successful allocations and do not allocate.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: GlobalAlloc's caller supplies a valid layout.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            LIVE.fetch_add(layout.size() as isize, Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size() as isize, Relaxed);
        // SAFETY: This pointer was allocated by System with this layout.
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: The pointer and both sizes meet GlobalAlloc's contract for System.
        let ptr = unsafe { System.realloc(ptr, layout, size) };
        if !ptr.is_null() {
            LIVE.fetch_add(size as isize - layout.size() as isize, Relaxed);
        }
        ptr
    }
}

fn seed_calls(path: &Path, count: usize) {
    let mut file = BufWriter::new(std::fs::File::create(path).unwrap());
    writeln!(file, r#"{{"format":"call-records","version":7}}"#).unwrap();
    for index in 0..count {
        let state = match index % 20 {
            0 => CallState::Unknown,
            1..=4 => CallState::Refused,
            _ => CallState::Replied,
        };
        let row = CallRecord {
            principal: "reserved:test-runner".into(),
            call_key: format!("fixture:session:{}:call:{index:05}", index % 5),
            scope: Some(ScopeIdentity {
                owner: "reserved:test-head".into(),
                reference: format!("fixture-scope-{}", index % 5),
                scope_epoch: 1,
            }),
            state,
            outcome: match state {
                CallState::Replied => Some("ok".into()),
                CallState::Refused => Some("refused".into()),
                _ => None,
            },
            refusal_reason: (state == CallState::Refused).then(|| "not_available".into()),
            effect_status: (index % 2 == 0).then(|| "not_started".into()),
            posts_returned: (index % 2 == 0).then_some(0),
            origin: Default::default(),
            started_at_ms: index as u64 + 1,
            settled_at_ms: Some(index as u64 + 2),
            handoff: None,
        };
        serde_json::to_writer(&mut file, &row).unwrap();
        writeln!(file).unwrap();
    }
    file.flush().unwrap();
}

fn launch_storage(path: &Path) -> FilesystemJournalStorage {
    FilesystemJournalStorage::new(path)
        .with_format_floor(FormatFloor::at(path.with_extension("floor")))
}

fn seed_launches(path: &Path) {
    let storage = InMemoryJournalStorage::new();
    let mut config = launch_journal_config();
    config.journal_finished_history_bytes = config.journal_retention_bytes;
    let mut journal = DurableLaunchJournal::open(config, storage.clone()).unwrap();
    for index in 0..290 {
        let intent = AuthorizedLaunchIntent {
            format_version: "ck-browser-launch-attestation/v6".into(),
            launch_attempt_id: format!("fixture-launch-{index:04}"),
            holder_id: "fixture-holder".into(),
            route: LaunchRouteIdentity {
                principal: "reserved:test-runner".into(),
                conversation_key: "fixture-conversation".into(),
                agent_project_id: "fixture-project".into(),
                session_kind: SessionKind::Primary,
            },
            profile: LaunchProfileIdentity {
                profile_uuid: "fixture-profile".into(),
                canonical_profile_path: b"/fixture/isolated/browser/profile".to_vec(),
                disposition: LaunchProfile::Registry(ProfileDisposition::Durable),
            },
            verified_executable_identity: VerifiedExecutableIdentity::CodeSignedFile {
                signing_identifier: "com.example.fixture".into(),
                slice_code_hashes: ["00".repeat(20)].into(),
            },
            launch_vector: VerifiedLaunchVector {
                executable: b"/fixture/bin/browser".to_vec(),
                arguments: vec![b"--no-first-run".to_vec(), vec![b'x'; 1400]],
                environment: Vec::new(),
            },
            #[cfg(windows)]
            supervisor_generation: None,
        };
        let mut handle = journal.record_intent(&intent).unwrap();
        let generation = LaunchGenerationRecord {
            intent,
            process_generation: BrowserProcessGeneration {
                pid: 4242,
                start_time_micros: 10_000 + index,
                boot_id: None,
                #[cfg(windows)]
                generation_unit: None,
            },
        };
        journal.record_generation(&mut handle, &generation).unwrap();
        let claim = ExecutableIdentityClaim::CodeSigned {
            signing_identifier: "com.example.fixture".into(),
            unique_code_hash: "00".repeat(20),
        };
        let id = generation.intent.launch_attempt_id.clone();
        journal
            .commit_attestation(
                &mut handle,
                &LaunchAttestationRecord {
                    generation,
                    observed_executable_identity: claim.clone(),
                    executable_identity_chain: ExecutableIdentityChain::NoWalkPerformed {
                        attestation: ExecutableIdentityRecord { claim, path: None },
                    },
                    executable_identity_checkpoints:
                        ExecutableIdentityCheckpoints::BeforeSpawnAndAfterExec,
                },
            )
            .unwrap();
        journal
            .finalize_session(&id, BrowserSessionTerminalOutcome::Closed)
            .unwrap();
    }
    assert!(journal.read_attempt(1).is_ok());
    assert!(journal.read_attempt(290).is_ok());
    launch_storage(path).save(&storage.load().unwrap()).unwrap();
}

fn measure(path: &Path, count: usize, shared: isize) -> (isize, isize, isize) {
    let calls_path = path.join(CALL_RECORD_FILE);
    seed_calls(&calls_path, count);
    let browser_path = path.join("browser-launch.json");
    let before = LIVE.load(Relaxed);
    let mut planes = Planes::with_browser_config_journaling(
        Arc::new(HealthState::new()),
        None,
        JournalPersistence::Isolated,
    );
    let planes_only = LIVE.load(Relaxed);
    planes.calls = Arc::new(CallRecords::open(
        Box::new(
            FilesystemCallRecordStorage::new(&calls_path)
                .with_format_floor(FormatFloor::at(calls_path.with_extension("floor"))),
        ),
        20_000,
    ));
    let calls = LIVE.load(Relaxed);
    let browser =
        DurableLaunchJournal::open(launch_journal_config(), launch_storage(&browser_path)).unwrap();
    let after = LIVE.load(Relaxed);
    assert_eq!(planes.calls.record_count(), count);
    assert!(browser.read_attempt(290).is_ok());
    eprintln!(
        "{count} calls: {} bytes in planes, {} added by calls, {} added by browser history",
        planes_only - before + shared,
        calls - planes_only,
        after - calls
    );
    (after - before + shared, calls - planes_only, after - calls)
}

#[tokio::test]
async fn startup_live_heap_with_ended_calls_and_browser_history_is_bounded() {
    // Measure process-wide tables once and count them with both independent starts.
    let before = LIVE.load(Relaxed);
    drop(Planes::with_browser_config_journaling(
        Arc::new(HealthState::new()),
        None,
        JournalPersistence::Isolated,
    ));
    let shared = LIVE.load(Relaxed) - before;
    let small = ScratchDir::new("heap-1300-calls");
    let full = ScratchDir::new("heap-20000-calls");
    let browser_path = small.path().join("browser-launch.json");
    seed_launches(&browser_path);
    std::fs::copy(&browser_path, full.path().join("browser-launch.json")).unwrap();
    let mut untrimmed_config = launch_journal_config();
    untrimmed_config.journal_finished_history_bytes = untrimmed_config.journal_retention_bytes;
    let before = LIVE.load(Relaxed);
    let untrimmed =
        DurableLaunchJournal::open(untrimmed_config, launch_storage(&browser_path)).unwrap();
    let untrimmed_bytes = LIVE.load(Relaxed) - before;
    assert!(untrimmed.read_attempt(1).is_ok());
    eprintln!(
        "290 untrimmed starts: {untrimmed_bytes} bytes ({} bytes per start)",
        untrimmed_bytes / 290
    );
    drop(untrimmed);
    let small = measure(small.path(), 1_300, shared);
    let full = measure(full.path(), 20_000, shared);
    // Windows keeps finished starts for pre-intent recovery, so its plane has
    // a separate envelope for the same fixture.
    let (small_limit, full_limit) = if cfg!(windows) {
        (7_100_000, 13_100_000)
    } else {
        (1_600_000, 7_600_000)
    };
    assert!(small.0 < small_limit, "1,300 calls: {small:?}");
    assert!(full.0 < full_limit, "20,000 calls: {full:?}");
}
