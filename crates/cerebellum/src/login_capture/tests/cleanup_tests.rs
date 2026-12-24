//! The checked cleanup of the capture directory, on real private directories
//! under `/tmp` with scripted journal, process and lock evidence. Nothing
//! here reads the running system's processes or starts a browser.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

use crate::launch_recovery::{ProcessReading, ProfileEvidence, SingletonLockReading};

use super::super::cleanup::{self, Kept, MAX_CLEANUP_ENTRIES, PREVIOUS_SIGN_IN_MAY_BE_OPEN};
use super::super::scratch::Removal;
use super::super::test_support::{
    unused_profile_evidence, FakeEvidence, FakeLauncher, PrivateTree as Tree, Recorded, MARKER,
};
use super::*;

/// The attempt id a capture records for [`STALE_PROFILE`].
const STALE_ATTEMPT: &str = "capture-18f3a2b4c5d6e7f8-1a2b-3";

/// A module on the real file system rooted at `tree`, with the fakes.
fn host_fixture(tree: &Tree) -> Fixture {
    let root = tree.root.clone();
    fixture_with(move |env| {
        env.fs = Arc::new(HostFs);
        env.root = Some(root);
    })
}

fn set_use(fixture: &Fixture, evidence: Option<ProfileEvidence>) {
    *fixture.evidence.profile_use.lock().unwrap() = evidence;
}

fn set_recorded(fixture: &Fixture, ids: &[&str]) {
    *fixture.evidence.recorded.lock().unwrap() =
        Recorded::Only(ids.iter().map(|id| id.to_string()).collect());
}

fn use_reads(fixture: &Fixture) -> Vec<PathBuf> {
    fixture.evidence.use_reads.lock().unwrap().clone()
}

fn journal_queries(fixture: &Fixture) -> usize {
    fixture.evidence.journal_queries.lock().unwrap().len()
}

fn browser_uses_it() -> ProfileEvidence {
    ProfileEvidence {
        processes: ProcessReading::NamedBy { pid: 4242 },
        singleton_lock: SingletonLockReading::LiveBrowser { pid: 4242 },
    }
}

fn residue_reply(path: &Path) -> Value {
    json!({
        "outcome": "capture_residue_present",
        "path": path.display().to_string(),
        "remedy": PREVIOUS_SIGN_IN_MAY_BE_OPEN,
    })
}

/// A recorded profile a browser still uses outlives the startup cleanup and
/// the next sign-in's cleanup, and that sign-in starts no browser. Once the
/// evidence shows no browser uses it, the next sign-in removes exactly that
/// profile and goes ahead.
#[tokio::test]
async fn an_in_use_profile_survives_both_cleanups_until_its_browser_is_gone() {
    let tree = Tree::new();
    let stale = tree.profile(STALE_PROFILE);
    // Spelled like a profile, but outside the capture root.
    let outside = Tree::directory(&tree.base.join(STALE_PROFILE));
    let fixture = host_fixture(&tree);
    set_recorded(&fixture, &[STALE_ATTEMPT]);
    set_use(&fixture, Some(browser_uses_it()));

    fixture.module.sweep_at_startup();
    assert!(
        stale.join(MARKER).exists(),
        "the startup cleanup deleted a profile a browser uses"
    );

    let (outcome, question) = capture(&fixture, &ollama(), allow()).await;
    assert_eq!(outcome.reply, residue_reply(&stale));
    assert!(question.is_none(), "the person was asked anyway");
    assert_eq!(fixture.launcher.launches.load(SeqCst), 0);
    assert!(stale.join(MARKER).exists());
    assert_eq!(use_reads(&fixture), vec![stale.clone(), stale.clone()]);

    set_use(&fixture, Some(unused_profile_evidence()));
    let (outcome, _) = capture(&fixture, &ollama(), allow()).await;
    assert_eq!(outcome.reply["outcome"], "captured", "{}", outcome.reply);
    assert_eq!(fixture.launcher.launches.load(SeqCst), 1);
    assert!(!stale.exists());
    assert!(outside.join(MARKER).exists());
    // The capture removed its own profile too, so the root is empty.
    assert_eq!(tree.entries(), Vec::<PathBuf>::new());
}

/// A private directory with a profile name but no matching launch intent
/// is kept even when no browser uses it, and its process evidence is not
/// even read. With the intent recorded, the same directory is removed.
#[tokio::test]
async fn a_correctly_named_profile_without_its_intent_is_kept() {
    let tree = Tree::new();
    let stale = tree.profile(STALE_PROFILE);
    let fixture = host_fixture(&tree);
    set_recorded(&fixture, &["capture-18f3a2b4c5d6e7f8-1a2b-4"]);

    fixture.module.sweep_at_startup();
    assert!(stale.join(MARKER).exists());
    let (outcome, _) = capture(&fixture, &ollama(), allow()).await;
    assert_eq!(outcome.reply, residue_reply(&stale));
    assert_eq!(fixture.launcher.launches.load(SeqCst), 0);
    assert_eq!(use_reads(&fixture), Vec::<PathBuf>::new());
    let queries = fixture.evidence.journal_queries.lock().unwrap().clone();
    assert_eq!(queries.len(), 2);
    for query in queries {
        assert_eq!(query.keys().collect::<Vec<_>>(), vec![STALE_ATTEMPT]);
        let candidate = &query[STALE_ATTEMPT];
        assert_eq!(candidate.directory, stale);
        assert!(candidate.stamp.starts_with(CAPTURE_STAMP_PREFIX));
    }

    set_recorded(&fixture, &[STALE_ATTEMPT]);
    fixture.module.sweep_at_startup();
    assert!(!stale.exists());
}

/// Without published evidence (before the launch service exists) nothing
/// left over can be proved removable.
#[test]
fn no_published_evidence_keeps_everything() {
    let tree = Tree::new();
    let stale = tree.profile(STALE_PROFILE);
    let template = fixture();
    let module = CaptureModule::new(CaptureEnv {
        fs: Arc::new(HostFs),
        root: Some(tree.root.clone()),
        ..template.module.env.clone()
    });
    module.sweep_at_startup();
    assert!(stale.join(MARKER).exists());
}

/// Evidence that is unread, incomplete, or names a browser keeps a
/// recorded profile and stops the sign-in before any browser starts.
#[tokio::test]
async fn unknown_or_partial_process_evidence_keeps_the_profile() {
    let readings = [
        None,
        Some(ProfileEvidence {
            processes: ProcessReading::Unreadable,
            singleton_lock: SingletonLockReading::Absent,
        }),
        Some(ProfileEvidence {
            processes: ProcessReading::NamedBy { pid: 7 },
            singleton_lock: SingletonLockReading::Absent,
        }),
        Some(ProfileEvidence {
            processes: ProcessReading::NoneNamesDirectory { examined: 3 },
            singleton_lock: SingletonLockReading::LiveBrowser { pid: 7 },
        }),
        Some(ProfileEvidence {
            processes: ProcessReading::NoneNamesDirectory { examined: 3 },
            singleton_lock: SingletonLockReading::OtherHost,
        }),
        Some(ProfileEvidence {
            processes: ProcessReading::NoneNamesDirectory { examined: 3 },
            singleton_lock: SingletonLockReading::Unreadable,
        }),
    ];
    for reading in readings {
        let tree = Tree::new();
        let stale = tree.profile(STALE_PROFILE);
        let fixture = host_fixture(&tree);
        set_use(&fixture, reading.clone());
        fixture.module.sweep_at_startup();
        assert!(stale.join(MARKER).exists(), "{reading:?}");
        let (outcome, _) = capture(&fixture, &ollama(), allow()).await;
        assert_eq!(outcome.reply, residue_reply(&stale), "{reading:?}");
        assert_eq!(fixture.launcher.launches.load(SeqCst), 0, "{reading:?}");
        assert!(stale.join(MARKER).exists(), "{reading:?}");
    }
}

/// Only a private directory of this user's with a profile name, directly
/// inside a private capture root, is looked up at all: nothing else reaches
/// the journal or the process table, and nothing else is deleted.
#[tokio::test]
async fn entries_not_shaped_like_a_profile_are_kept_unread() {
    let tree = Tree::new();
    let victim = Tree::directory(&tree.base.join("victim"));
    let link = tree.root.join(STALE_PROFILE);
    symlink(&victim, &link).unwrap();
    let misnamed = tree.profile("profile-stale");
    let shared = tree.profile("profile-18f3a2b4c5d6e7f8-1a2b-4");
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o755)).unwrap();
    let file = tree.root.join("profile-18f3a2b4c5d6e7f8-1a2b-5");
    std::fs::write(&file, b"synthetic").unwrap();
    let fixture = host_fixture(&tree);

    fixture.module.sweep_at_startup();
    assert_eq!(journal_queries(&fixture), 0);
    assert_eq!(use_reads(&fixture), Vec::<PathBuf>::new());
    assert!(victim.join(MARKER).exists());
    let mut kept = vec![link, misnamed, shared, file];
    kept.sort();
    assert_eq!(tree.entries(), kept);

    let (outcome, _) = capture(&fixture, &ollama(), allow()).await;
    assert_eq!(outcome.reply["outcome"], "capture_residue_present");
    assert!(kept
        .iter()
        .any(|path| outcome.reply["path"] == path.display().to_string()));
    assert_eq!(fixture.launcher.launches.load(SeqCst), 0);
    assert_eq!(journal_queries(&fixture), 0);
    assert!(victim.join(MARKER).exists());
}

/// A capture root that is a symbolic link, or that others may open, proves
/// nothing about what is inside it.
#[tokio::test]
async fn an_unproven_capture_root_keeps_everything() {
    for symlinked in [true, false] {
        let tree = Tree::new();
        let stale = tree.profile(STALE_PROFILE);
        let root = if symlinked {
            let link = tree.base.join("linked-root");
            symlink(&tree.root, &link).unwrap();
            link
        } else {
            std::fs::set_permissions(&tree.root, std::fs::Permissions::from_mode(0o755)).unwrap();
            tree.root.clone()
        };
        let fixture = fixture_with(|env| {
            env.fs = Arc::new(HostFs);
            env.root = Some(root.clone());
        });
        fixture.module.sweep_at_startup();
        let (outcome, _) = capture(&fixture, &ollama(), allow()).await;
        assert_eq!(
            outcome.reply,
            json!({
                "outcome": "capture_residue_present",
                "path": root.display().to_string(),
                "remedy": PREVIOUS_SIGN_IN_MAY_BE_OPEN,
                "reason": "capture_directory_unreadable",
            }),
            "symlinked root: {symlinked}"
        );
        assert!(stale.join(MARKER).exists());
        assert_eq!(journal_queries(&fixture), 0);
        assert_eq!(fixture.launcher.launches.load(SeqCst), 0);
    }
}

#[derive(Clone, Copy, Debug)]
enum Swap {
    /// Another directory of the same name takes the profile's place.
    Profile,
    /// A symbolic link to a directory outside the root takes its place.
    ProfileForLink,
    /// Another directory takes the capture root's place.
    Root,
}

/// An entry that changes between its checks and the deletion is kept, and
/// nothing it now points at is deleted.
#[test]
fn a_swap_after_the_checks_keeps_everything() {
    for swap in [Swap::Profile, Swap::ProfileForLink, Swap::Root] {
        let tree = Tree::new();
        let stale = tree.profile(STALE_PROFILE);
        let moved_profile = tree.base.join("moved-profile");
        let moved_root = tree.base.join("moved-root");
        let victim = Tree::directory(&tree.base.join("victim"));
        let fixture = host_fixture(&tree);
        let swapped = Arc::new(AtomicBool::new(false));
        let (root, once) = (tree.root.clone(), Arc::clone(&swapped));
        let (target, victim_path) = (stale.clone(), victim.clone());
        let (to_profile, to_root) = (moved_profile.clone(), moved_root.clone());
        *fixture.evidence.during_use_read.lock().unwrap() = Some(Box::new(move |_| {
            if once.swap(true, SeqCst) {
                return;
            }
            match swap {
                Swap::Profile => {
                    std::fs::rename(&target, &to_profile).unwrap();
                    Tree::directory(&target);
                }
                Swap::ProfileForLink => {
                    std::fs::rename(&target, &to_profile).unwrap();
                    symlink(&victim_path, &target).unwrap();
                }
                Swap::Root => {
                    std::fs::rename(&root, &to_root).unwrap();
                    cerebellum_core::private_fs::create_dir(&root).unwrap();
                    Tree::directory(&target);
                }
            }
        }));

        fixture.module.sweep_at_startup();
        assert!(swapped.load(SeqCst), "{swap:?}");
        assert!(victim.join(MARKER).exists(), "{swap:?}");
        match swap {
            Swap::Profile => {
                assert!(stale.join(MARKER).exists(), "{swap:?}");
                assert!(moved_profile.join(MARKER).exists(), "{swap:?}");
            }
            Swap::ProfileForLink => {
                assert!(std::fs::symlink_metadata(&stale)
                    .unwrap()
                    .file_type()
                    .is_symlink());
                assert!(moved_profile.join(MARKER).exists(), "{swap:?}");
            }
            Swap::Root => {
                assert!(stale.join(MARKER).exists(), "{swap:?}");
                assert!(moved_root.join(STALE_PROFILE).join(MARKER).exists());
            }
        }
    }
}

/// While a capture holds the slot, the startup cleanup leaves the directory
/// alone: the capture runs the same cleanup itself.
#[test]
fn a_running_capture_keeps_the_startup_cleanup_away() {
    let tree = Tree::new();
    let stale = tree.profile(STALE_PROFILE);
    let fixture = host_fixture(&tree);
    let held = fixture.module.try_begin().expect("the capture slot");
    fixture.module.sweep_at_startup();
    assert!(stale.join(MARKER).exists());
    assert_eq!(journal_queries(&fixture), 0);
    drop(held);
    fixture.module.sweep_at_startup();
    assert!(!stale.exists());
}

/// A capture call dropped while its cleanup is still reading evidence keeps
/// the capture slot until that cleanup ends: meanwhile no other capture
/// starts and the startup cleanup stays away. Once it ends, captures go on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_capture_keeps_the_slot_until_its_cleanup_ends() {
    let tree = Tree::new();
    let stale = tree.profile(STALE_PROFILE);
    let fixture = host_fixture(&tree);
    let gate = Arc::new(BlockingGate::default());
    let held = Arc::clone(&gate);
    *fixture.evidence.during_use_read.lock().unwrap() = Some(Box::new(move |_| held.pass()));
    let request = ollama();
    {
        let first = capture(&fixture, &request, allow());
        tokio::pin!(first);
        for _ in 0..5_000 {
            std::future::poll_fn(|cx| {
                assert!(std::future::Future::poll(first.as_mut(), cx).is_pending());
                std::task::Poll::Ready(())
            })
            .await;
            if gate.entered() {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
            tokio::task::yield_now().await;
        }
        assert!(gate.entered(), "the cleanup never reached the evidence");
    }

    let (outcome, question) = tokio::time::timeout(
        Duration::from_secs(10),
        capture(&fixture, &ollama(), allow()),
    )
    .await
    .expect("a second capture waited on the first one's cleanup");
    assert_eq!(outcome.reply["outcome"], "capture_in_progress");
    assert!(question.is_none());
    fixture.module.sweep_at_startup();
    assert_eq!(use_reads(&fixture), vec![stale.clone()]);
    assert!(stale.join(MARKER).exists());

    gate.open();
    let mut freed = false;
    for _ in 0..2_000 {
        if fixture.module.try_begin().is_some() {
            freed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(freed, "the slot was never released");
    assert!(!stale.exists(), "the held cleanup did not finish its work");
    let (outcome, _) = capture(&fixture, &ollama(), allow()).await;
    assert_eq!(outcome.reply["outcome"], "captured", "{}", outcome.reply);
}

/// One pass reads a bounded number of entries plus one witness and stops;
/// the witness and everything after it are kept.
#[test]
fn one_cleanup_reads_a_bounded_number_of_entries() {
    let tree = Tree::new();
    for index in 0..MAX_CLEANUP_ENTRIES + 5 {
        tree.profile(&format!("profile-a-b-{:x}", 0x100 + index));
    }
    let fixture = host_fixture(&tree);
    fixture.module.sweep_at_startup();
    // Each removed entry is read twice: before its removal starts and at
    // the removal's gate. No entry past the bound is read at all.
    let reads = use_reads(&fixture);
    assert_eq!(reads.len(), 2 * MAX_CLEANUP_ENTRIES);
    assert_eq!(
        reads.iter().collect::<BTreeSet<_>>().len(),
        MAX_CLEANUP_ENTRIES
    );
    assert_eq!(tree.entries().len(), 5);

    // The walk itself stops after the bound: an endless directory is read
    // only that far.
    let pulled = AtomicUsize::new(0);
    let endless = std::iter::repeat_with(|| {
        pulled.fetch_add(1, SeqCst);
        Ok(PathBuf::from("/synthetic/entry"))
    });
    let sample = first_entries(endless, MAX_CLEANUP_ENTRIES + 1).unwrap();
    assert_eq!(sample.len(), MAX_CLEANUP_ENTRIES + 1);
    assert_eq!(pulled.load(SeqCst), MAX_CLEANUP_ENTRIES + 1);
}

/// The report never grows past the bound plus the witness.
#[test]
fn a_report_holds_at_most_the_bound_and_one_witness() {
    let tree = Tree::new();
    for index in 0..MAX_CLEANUP_ENTRIES + 5 {
        tree.profile(&format!("profile-stale-{index}"));
    }
    let fixture = host_fixture(&tree);
    let report = cleanup::checked_cleanup(&fixture.module.cleanup_inputs(), &tree.root);
    assert_eq!(report.kept.len(), MAX_CLEANUP_ENTRIES + 1);
    assert_eq!(
        report
            .kept
            .iter()
            .filter(|(_, kept)| *kept == Kept::NotExamined)
            .count(),
        1
    );
}

/// A launcher that keeps the profile when its browser's close is unproven,
/// as the automatic launch does.
struct RetainingLauncher(Arc<FakeLauncher>);

impl CaptureLauncher for RetainingLauncher {
    #[cfg(all(windows, windows_agent_browser_reviewed))]
    fn preflight_capture(&self) -> Result<(), Value> {
        Ok(())
    }

    fn launch_capture(
        &self,
        accepted: &AcceptedBindFacts,
        launch_attempt_id: &str,
        placement: &CapturePlacement,
    ) -> Result<Box<dyn CaptureBrowser>, CaptureLaunchRefusal> {
        self.0
            .launch_capture(accepted, launch_attempt_id, placement)
    }

    fn scratch_on_unproven_cleanup(&self) -> CaptureScratch {
        CaptureScratch::Retain
    }
}

/// A browser whose close failed keeps its profile, and the next sign-in
/// refuses while that browser may still run. Once the evidence shows it
/// gone, the next sign-in removes that profile and goes ahead: the journal
/// holds the intent its launch recorded.
#[tokio::test]
async fn a_failed_close_keeps_the_profile_until_the_browser_is_shown_gone() {
    let tree = Tree::new();
    let fixture = host_fixture(&tree);
    set_recorded(&fixture, &[]);
    fixture
        .module
        .set_launcher(Arc::new(RetainingLauncher(Arc::clone(&fixture.launcher))));
    fixture.launcher.script.lock().unwrap().close_fails = true;
    let (outcome, _) = capture(&fixture, &ollama(), allow()).await;
    assert_ne!(outcome.reply["outcome"], "captured", "{}", outcome.reply);
    assert_eq!(fixture.vault.calls(), 0);
    let retained = fixture.launcher.placements.lock().unwrap()[0]
        .profile_directory()
        .to_path_buf();
    assert_eq!(tree.entries(), vec![retained.clone()]);
    record_launch_intents(&fixture);

    set_use(&fixture, Some(browser_uses_it()));
    let (outcome, _) = capture(&fixture, &ollama(), allow()).await;
    assert_eq!(outcome.reply, residue_reply(&retained));
    assert_eq!(fixture.launcher.launches.load(SeqCst), 1);
    assert!(retained.exists());

    fixture.launcher.script.lock().unwrap().close_fails = false;
    set_use(&fixture, Some(unused_profile_evidence()));
    let (outcome, _) = capture(&fixture, &ollama(), allow()).await;
    assert_eq!(outcome.reply["outcome"], "captured", "{}", outcome.reply);
    assert_eq!(fixture.launcher.launches.load(SeqCst), 2);
    assert_eq!(tree.entries(), Vec::<PathBuf>::new());
}

/// Record in the fake journal the intent each launch so far wrote: its
/// attempt, its profile directory and the creation stamp it carried as its
/// profile uuid. The cleanup matches all three against the directory as it
/// is now.
fn record_launch_intents(fixture: &Fixture) {
    let intents = fixture
        .launcher
        .placements
        .lock()
        .unwrap()
        .iter()
        .map(|placement| {
            let directory = placement.profile_directory().to_path_buf();
            let name = directory.file_name().unwrap().to_str().unwrap();
            let attempt = format!("capture-{}", name.strip_prefix("profile-").unwrap());
            let stamp = placement.creation_stamp().unwrap().to_owned();
            (attempt, CaptureCandidate { directory, stamp })
        })
        .collect();
    *fixture.evidence.recorded.lock().unwrap() = Recorded::Intents(intents);
}

/// A profile this same process created, kept after its browser's close
/// failed, is not removed by any later cleanup without the intent its
/// launch recorded, even once no browser uses it: the startup cleanup keeps
/// it, the next sign-in is refused, and no browser starts. Its process
/// evidence is never even read.
#[tokio::test]
async fn a_profile_this_process_made_without_its_intent_is_kept() {
    let tree = Tree::new();
    let fixture = host_fixture(&tree);
    set_recorded(&fixture, &[]);
    let (retained, attempt) = retained_profile(&fixture).await;
    std::fs::write(retained.join(MARKER), b"synthetic").unwrap();
    set_use(&fixture, Some(unused_profile_evidence()));
    fixture.module.sweep_at_startup();
    assert!(retained.join(MARKER).exists());
    let (outcome, question) = capture(&fixture, &ollama(), allow()).await;
    assert_eq!(outcome.reply, residue_reply(&retained));
    assert!(question.is_none(), "the person was asked anyway");
    assert_eq!(fixture.launcher.launches.load(SeqCst), 1);
    assert!(retained.join(MARKER).exists());
    assert_eq!(tree.entries(), vec![retained.clone()]);
    assert_eq!(use_reads(&fixture), Vec::<PathBuf>::new());
    assert!(fixture
        .module
        .created_profiles
        .lock()
        .unwrap()
        .contains_key(&retained));

    // An intent for this attempt and path with another stamp vouches for
    // nothing either.
    *fixture.evidence.recorded.lock().unwrap() = Recorded::Intents(BTreeMap::from([(
        attempt,
        CaptureCandidate {
            directory: retained.clone(),
            stamp: format!("{CAPTURE_STAMP_PREFIX}00"),
        },
    )]));
    fixture.module.sweep_at_startup();
    let (outcome, _) = capture(&fixture, &ollama(), allow()).await;
    assert_eq!(outcome.reply, residue_reply(&retained));
    assert_eq!(fixture.launcher.launches.load(SeqCst), 1);
    assert!(retained.join(MARKER).exists());

    // With the intent its launch recorded, the same profile goes.
    record_launch_intents(&fixture);
    fixture.module.sweep_at_startup();
    assert!(!retained.exists());
}

/// Without its intent in the journal, a restarted module keeps a profile an
/// earlier run made.
#[tokio::test]
async fn a_profile_made_before_a_restart_needs_its_intent() {
    let tree = Tree::new();
    let fixture = host_fixture(&tree);
    set_recorded(&fixture, &[]);
    fixture
        .module
        .set_launcher(Arc::new(RetainingLauncher(Arc::clone(&fixture.launcher))));
    fixture.launcher.script.lock().unwrap().close_fails = true;
    let (outcome, _) = capture(&fixture, &ollama(), allow()).await;
    assert_ne!(outcome.reply["outcome"], "captured", "{}", outcome.reply);
    let retained = tree.entries();
    assert_eq!(retained.len(), 1);

    let restarted = host_fixture(&tree);
    set_recorded(&restarted, &[]);
    restarted.module.sweep_at_startup();
    assert_eq!(tree.entries(), retained);
    assert_eq!(use_reads(&restarted), Vec::<PathBuf>::new());
}

/// Where captures cannot run, a capture is refused before the directory is
/// looked at, and the startup cleanup reads and deletes nothing.
#[tokio::test]
async fn an_unsupported_platform_never_reads_or_deletes_the_directory() {
    let tree = Tree::new();
    let stale = tree.profile(STALE_PROFILE);
    let unrelated = tree.root.join("unrelated-file");
    std::fs::write(&unrelated, b"synthetic").unwrap();
    let root = tree.root.clone();
    let fixture = fixture_with(move |env| {
        env.fs = Arc::new(HostFs);
        env.root = Some(root);
        env.platform_supported = false;
    });
    let (outcome, _) = capture(&fixture, &ollama(), allow()).await;
    assert_eq!(outcome.reply["outcome"], "capture_unsupported_on_platform");
    fixture.module.sweep_at_startup();
    assert!(stale.join(MARKER).exists());
    assert!(unrelated.exists());
    assert_eq!(journal_queries(&fixture), 0);
    assert_eq!(use_reads(&fixture), Vec::<PathBuf>::new());
}

#[test]
fn profile_names_follow_the_capture_id() {
    let id = new_capture_id();
    assert_eq!(
        cleanup::capture_id_of(&format!("profile-{id}")),
        Some(id.as_str())
    );
    for name in [
        "profile-stale",
        "profile-a-b",
        "profile-a-b-c-d",
        "profile-A-b-c",
        "profile-a--c",
        "profile-a-b-g",
        "cookies-a-b-c",
    ] {
        assert_eq!(cleanup::capture_id_of(name), None, "{name}");
    }
}

#[test]
fn the_fake_journal_answers_only_named_attempts() {
    let evidence = FakeEvidence::default();
    *evidence.recorded.lock().unwrap() = Recorded::Only(BTreeSet::from([STALE_ATTEMPT.into()]));
    let candidate = |directory: &str| CaptureCandidate {
        directory: PathBuf::from(directory),
        stamp: format!("{CAPTURE_STAMP_PREFIX}00"),
    };
    let candidates = BTreeMap::from([
        (STALE_ATTEMPT.to_string(), candidate("/a")),
        ("capture-1-2-3".to_string(), candidate("/b")),
    ]);
    assert_eq!(
        evidence.recorded_captures(&candidates),
        BTreeSet::from([STALE_ATTEMPT.to_string()])
    );
}

/// Leave one profile behind with a failed close, so this process remembers
/// the identity it created, and return it with the attempt id its intent
/// would carry.
async fn retained_profile(fixture: &Fixture) -> (PathBuf, String) {
    fixture
        .module
        .set_launcher(Arc::new(RetainingLauncher(Arc::clone(&fixture.launcher))));
    fixture.launcher.script.lock().unwrap().close_fails = true;
    let (outcome, _) = capture(fixture, &ollama(), allow()).await;
    assert_ne!(outcome.reply["outcome"], "captured", "{}", outcome.reply);
    fixture.launcher.script.lock().unwrap().close_fails = false;
    let retained = fixture.launcher.placements.lock().unwrap()[0]
        .profile_directory()
        .to_path_buf();
    let name = retained.file_name().unwrap().to_str().unwrap();
    let attempt = format!("capture-{}", name.strip_prefix("profile-").unwrap());
    (retained, attempt)
}

/// A directory this process created, replaced by another before the next
/// cleanup starts, is kept even though the journal records an intent for
/// its path: the identity this process saw at creation no longer matches.
/// Both the moved original and the replacement survive and no browser
/// starts. Without the swap, the same record lets the cleanup remove it.
#[tokio::test]
async fn a_replaced_directory_is_kept_despite_a_matching_record() {
    let tree = Tree::new();
    let fixture = host_fixture(&tree);
    let (retained, attempt) = retained_profile(&fixture).await;
    std::fs::write(retained.join(MARKER), b"synthetic").unwrap();
    let moved = tree.base.join("moved-original");
    std::fs::rename(&retained, &moved).unwrap();
    Tree::directory(&retained);
    set_recorded(&fixture, &[&attempt]);

    let (outcome, _) = capture(&fixture, &ollama(), allow()).await;
    assert_eq!(outcome.reply, residue_reply(&retained));
    assert_eq!(fixture.launcher.launches.load(SeqCst), 1);
    assert!(retained.join(MARKER).exists());
    assert!(moved.join(MARKER).exists());
    fixture.module.sweep_at_startup();
    assert!(retained.join(MARKER).exists());
    assert_eq!(use_reads(&fixture), Vec::<PathBuf>::new());

    let unswapped = Tree::new();
    let fixture = host_fixture(&unswapped);
    let (retained, attempt) = retained_profile(&fixture).await;
    set_recorded(&fixture, &[&attempt]);
    let (outcome, _) = capture(&fixture, &ollama(), allow()).await;
    assert_eq!(outcome.reply["outcome"], "captured", "{}", outcome.reply);
    assert!(!retained.exists());
    assert_eq!(unswapped.entries(), Vec::<PathBuf>::new());
}

/// Profile directories are created exclusively: whatever is already at the
/// path, a directory or a symbolic link, makes creation fail and is left as
/// it was.
#[test]
fn profile_directory_creation_never_adopts_an_existing_path() {
    let tree = Tree::new();
    let existing = tree.profile(STALE_PROFILE);
    let error = HostFs.create_profile_dir(&existing).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert!(existing.join(MARKER).exists());

    let victim = Tree::directory(&tree.base.join("victim"));
    let link = tree.root.join("profile-18f3a2b4c5d6e7f8-1a2b-4");
    symlink(&victim, &link).unwrap();
    assert!(HostFs.create_profile_dir(&link).is_err());
    assert!(std::fs::symlink_metadata(&link)
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(victim.join(MARKER).exists());
    assert_eq!(std::fs::read_dir(&victim).unwrap().count(), 1);
}

/// Removal needs the complete identity recorded for the root and the
/// directory. With the same device and inode but a different birth time or
/// volume, or with the stable identity missing, nothing is removed.
#[test]
fn removal_requires_the_complete_recorded_identity() {
    let tree = Tree::new();
    let name = std::ffi::OsStr::new(STALE_PROFILE);
    let created = HostFs.create_profile(&tree.root, name).unwrap();
    let directory = tree.root.join(STALE_PROFILE);
    std::fs::write(directory.join(MARKER), b"synthetic").unwrap();
    let (root, profile) = created.stable.unwrap();
    let mismatches = [
        Some((
            root,
            StableIdentity {
                birth_seconds: profile.birth_seconds + 1,
                ..profile
            },
        )),
        Some((
            root,
            StableIdentity {
                volume_uuid: [9; 16],
                ..profile
            },
        )),
        Some((
            StableIdentity {
                birth_nanoseconds: root.birth_nanoseconds + 1,
                ..root
            },
            profile,
        )),
        None,
    ];
    for stable in mismatches {
        let expected = ProfileIdentity { stable, ..created };
        let error = HostFs
            .remove_profile(&tree.root, name, &expected, &mut RemovalGate::new(|| true))
            .unwrap_err();
        assert!(identity_changed(&error), "{stable:?}: {error}");
        assert!(directory.join(MARKER).exists(), "{stable:?}");
    }
    HostFs
        .remove_profile(&tree.root, name, &created, &mut RemovalGate::new(|| true))
        .unwrap();
    assert!(!directory.exists());
}

/// A profile this process created whose stable identity no longer matches
/// the one read at creation is kept, though device and inode still match,
/// and the next sign-in starts no browser.
#[tokio::test]
async fn a_created_profile_with_a_different_stable_identity_is_kept() {
    let tree = Tree::new();
    let fixture = host_fixture(&tree);
    let (retained, _) = retained_profile(&fixture).await;
    {
        let mut created = fixture.module.created_profiles.lock().unwrap();
        let entry = created.get_mut(&retained).unwrap();
        let (root, profile) = entry.stable.unwrap();
        entry.stable = Some((
            root,
            StableIdentity {
                birth_seconds: profile.birth_seconds + 1,
                ..profile
            },
        ));
    }
    let (outcome, _) = capture(&fixture, &ollama(), allow()).await;
    assert_eq!(outcome.reply, residue_reply(&retained));
    assert_eq!(fixture.launcher.launches.load(SeqCst), 1);
    assert!(retained.exists());
}

/// A child planted only by the test below, so its hook ignores every other
/// removal running at the same time.
const VANISHING: &str = "vanishing-entry-5f1c8e";

/// Holds the removal hook for one test at a time, and clears the hook when
/// that test ends, even on failure.
struct HookGuard {
    _holder: tokio::sync::MutexGuard<'static, ()>,
}

/// Only one test at a time sets the removal hook, which every removal in
/// this test binary runs.
static HOOK_HOLDER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

impl HookGuard {
    async fn take() -> Self {
        Self {
            _holder: HOOK_HOLDER.lock().await,
        }
    }
}

impl Drop for HookGuard {
    fn drop(&mut self) {
        *super::super::host_fs::BEFORE_CHILD
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

/// Make `VANISHING` leave `directory` for `away` the next time a removal is
/// about to open it, once.
fn arm_vanishing(directory: &Path, away: &Path) {
    let (from, to) = (directory.join(VANISHING), away.to_path_buf());
    let fired = AtomicBool::new(false);
    *super::super::host_fs::BEFORE_CHILD.lock().unwrap() = Some(Box::new(move |child| {
        if child == VANISHING && !fired.swap(true, SeqCst) {
            std::fs::rename(&from, &to).unwrap();
        }
    }));
}

/// An entry that disappears while a profile is being removed leaves the
/// profile in place, and neither disposal nor the cleanup reports it gone:
/// only a profile proven absent counts as removed. The next sign-in is
/// refused without a launch; once nothing interferes, it goes ahead.
#[tokio::test]
async fn an_entry_vanishing_mid_removal_is_never_reported_as_removed() {
    let _guard = HookGuard::take().await;
    let tree = Tree::new();
    let fixture = host_fixture(&tree);
    let name = std::ffi::OsStr::new(STALE_PROFILE);
    let created = HostFs.create_profile(&tree.root, name).unwrap();
    let directory = tree.root.join(STALE_PROFILE);
    std::fs::write(directory.join(MARKER), b"synthetic").unwrap();
    std::fs::write(directory.join(VANISHING), b"synthetic").unwrap();
    fixture.module.remember_created(&directory, created);
    let away = tree.base.join(VANISHING);

    arm_vanishing(&directory, &away);
    let placement = CapturePlacement {
        root: tree.root.clone(),
        profile_directory: directory.clone(),
        creation_stamp: None,
    };
    assert_eq!(
        fixture
            .module
            .remove_created(&placement, RemovalGate::new(|| true)),
        Removal::Failed
    );
    assert!(directory.exists());
    assert!(fixture
        .module
        .created_profiles
        .lock()
        .unwrap()
        .contains_key(&directory));

    std::fs::rename(&away, directory.join(VANISHING)).unwrap();
    arm_vanishing(&directory, &away);
    let (outcome, _) = capture(&fixture, &ollama(), allow()).await;
    assert_eq!(outcome.reply["outcome"], "capture_residue_present");
    assert_eq!(outcome.reply["path"], directory.display().to_string());
    assert_eq!(fixture.launcher.launches.load(SeqCst), 0);
    assert!(directory.exists());

    *super::super::host_fs::BEFORE_CHILD.lock().unwrap() = None;
    let (outcome, _) = capture(&fixture, &ollama(), allow()).await;
    assert_eq!(outcome.reply["outcome"], "captured", "{}", outcome.reply);
    assert!(!directory.exists());
}

/// Two folders of one browser folder can't be removed, each for another reason.
/// Everything else goes, and the caller gets the reason of the first.
#[tokio::test]
async fn the_first_entry_that_stays_is_reported_and_the_rest_goes() {
    const FOLDER: &str = "stays-folder-7c41e2-";
    const INSIDE: &str = "stays-inside-7c41e2";
    let _guard = HookGuard::take().await;
    let tree = Tree::new();
    let profile = tree.root.join(STALE_PROFILE);
    for number in ["1", "2"] {
        let folder = profile.join(format!("{FOLDER}{number}"));
        cerebellum_core::private_fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(INSIDE), b"synthetic").unwrap();
    }
    // The listing has no order. With this many files, some come after a folder
    // that stays.
    for number in 0..20 {
        std::fs::write(profile.join(format!("file {number}")), b"synthetic").unwrap();
    }
    let met = Arc::new(std::sync::Mutex::new(Vec::<PathBuf>::new()));
    let (seen, inside, away) = (Arc::clone(&met), profile.clone(), tree.base.join("away"));
    *super::super::host_fs::BEFORE_CHILD.lock().unwrap() = Some(Box::new(move |child| {
        let mut met = seen.lock().unwrap();
        if child.to_string_lossy().starts_with(FOLDER) {
            met.push(inside.join(child));
            if met.len() == 2 {
                // The second folder can't even be opened.
                std::fs::rename(&met[1], &away).unwrap();
            }
        } else if child == INSIDE && met.len() == 1 {
            // The first one was listed already, so it isn't empty at the end.
            std::fs::write(met[0].join("late"), b"synthetic").unwrap();
        }
    }));

    let held = std::fs::File::open(&profile).unwrap();
    let error = super::super::remove_everything_in(&held).unwrap_err();

    assert_eq!(
        error.kind(),
        std::io::ErrorKind::DirectoryNotEmpty,
        "{error}"
    );
    let met = met.lock().unwrap();
    assert_eq!(met.len(), 2);
    assert_eq!(
        tree_of(&profile),
        [profile.clone(), met[0].clone(), met[0].join("late")]
    );
}

/// Entries planted only by the gate-order tests below, so their removal
/// hook ignores every other removal running at the same time.
const GATE_FILE: &str = "gate-order-file-3b9d27";
const GATE_DIRECTORY: &str = "gate-order-directory-3b9d27";

/// A private profile directory named [`STALE_PROFILE`] holding only entries
/// whose names [`GATE_FILE`] and [`GATE_DIRECTORY`] start with, one of them
/// nested, so every child the removal opens is one of them.
fn gate_order_profile(tree: &Tree) -> PathBuf {
    let profile = tree.root.join(STALE_PROFILE);
    cerebellum_core::private_fs::create_dir(&profile).unwrap();
    std::fs::write(profile.join(GATE_FILE), b"synthetic").unwrap();
    cerebellum_core::private_fs::create_dir(&profile.join(GATE_DIRECTORY)).unwrap();
    std::fs::write(profile.join(GATE_DIRECTORY).join(GATE_FILE), b"synthetic").unwrap();
    profile
}

/// Every entry under `profile`, itself included.
fn tree_of(profile: &Path) -> Vec<PathBuf> {
    let mut entries = vec![profile.to_path_buf()];
    let mut index = 0;
    while index < entries.len() {
        if entries[index].is_dir() {
            let mut children: Vec<PathBuf> = std::fs::read_dir(&entries[index])
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            children.sort();
            entries.extend(children);
        }
        index += 1;
    }
    entries
}

/// The removal reads the process and lock evidence a second time, after it
/// has checked the identities and listed what it removes first, and before
/// it removes anything. When that second reading shows a browser, the
/// whole tree stays, the next sign-in is refused and no browser starts.
/// Once both readings prove the profile unused, it goes.
#[tokio::test]
async fn a_second_reading_at_the_removal_gate_keeps_the_whole_tree() {
    let _guard = HookGuard::take().await;
    let tree = Tree::new();
    let profile = gate_order_profile(&tree);
    let before = tree_of(&profile);
    let fixture = host_fixture(&tree);
    set_recorded(&fixture, &[STALE_ATTEMPT]);
    // Whether the removal had begun opening the profile's entries when each
    // reading was taken.
    let listing = Arc::new(AtomicBool::new(false));
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let opened = Arc::clone(&listing);
    *super::super::host_fs::BEFORE_CHILD.lock().unwrap() = Some(Box::new(move |child| {
        if child == GATE_FILE || child == GATE_DIRECTORY {
            opened.store(true, SeqCst);
        }
    }));
    let (observed, record) = (Arc::clone(&listing), Arc::clone(&seen));
    *fixture.evidence.during_use_read.lock().unwrap() = Some(Box::new(move |_| {
        record.lock().unwrap().push(observed.swap(false, SeqCst));
    }));
    let script = || {
        *fixture.evidence.use_script.lock().unwrap() =
            [Some(unused_profile_evidence()), Some(browser_uses_it())].into();
    };

    script();
    fixture.module.sweep_at_startup();
    assert_eq!(*seen.lock().unwrap(), vec![false, true]);
    assert_eq!(tree_of(&profile), before);

    script();
    let (outcome, question) = capture(&fixture, &ollama(), allow()).await;
    assert_eq!(outcome.reply, residue_reply(&profile));
    assert!(question.is_none(), "the person was asked anyway");
    assert_eq!(fixture.launcher.launches.load(SeqCst), 0);
    assert_eq!(tree_of(&profile), before);
    assert_eq!(*seen.lock().unwrap(), vec![false, true, false, true]);

    fixture.module.sweep_at_startup();
    assert!(!profile.exists());
}

/// An empty profile is read a second time too, right before it is
/// unlinked, and kept when that reading is short of proof.
#[test]
fn an_empty_profile_is_kept_when_the_second_reading_refuses() {
    let tree = Tree::new();
    let profile = tree.root.join(STALE_PROFILE);
    cerebellum_core::private_fs::create_dir(&profile).unwrap();
    let fixture = host_fixture(&tree);
    set_recorded(&fixture, &[STALE_ATTEMPT]);
    *fixture.evidence.use_script.lock().unwrap() = [Some(unused_profile_evidence()), None].into();
    fixture.module.sweep_at_startup();
    assert_eq!(use_reads(&fixture), vec![profile.clone(), profile.clone()]);
    assert!(profile.is_dir());
    fixture.module.sweep_at_startup();
    assert!(!profile.exists());
}

/// The gate runs once, however many entries the removal unlinks, and a
/// refusal leaves every entry, nested ones included, as it was.
#[test]
fn a_refused_gate_removes_nothing_and_a_gate_runs_once() {
    let tree = Tree::new();
    for nested in [true, false] {
        let name = std::ffi::OsStr::new(STALE_PROFILE);
        let created = HostFs.create_profile(&tree.root, name).unwrap();
        let profile = tree.root.join(STALE_PROFILE);
        if nested {
            std::fs::write(profile.join(MARKER), b"synthetic").unwrap();
            Tree::directory(&profile.join("nested"));
            Tree::directory(&profile.join("nested").join("deeper"));
        }
        let before = tree_of(&profile);
        let calls = AtomicUsize::new(0);
        let error = HostFs
            .remove_profile(
                &tree.root,
                name,
                &created,
                &mut RemovalGate::new(|| {
                    calls.fetch_add(1, SeqCst);
                    false
                }),
            )
            .unwrap_err();
        assert!(profile_may_be_in_use(&error), "{error}");
        assert_eq!(calls.load(SeqCst), 1);
        assert_eq!(tree_of(&profile), before);

        let calls = AtomicUsize::new(0);
        HostFs
            .remove_profile(
                &tree.root,
                name,
                &created,
                &mut RemovalGate::new(|| {
                    calls.fetch_add(1, SeqCst);
                    true
                }),
            )
            .unwrap();
        assert_eq!(calls.load(SeqCst), 1);
        assert!(!profile.exists());
    }
}

/// Writes a marker into each profile it launches into, then launches as the
/// fake does; with `panics`, its launch task then fails, as a launch that
/// may have started a browser and lost its handle.
struct MarkingLauncher {
    inner: Arc<FakeLauncher>,
    panics: bool,
}

impl CaptureLauncher for MarkingLauncher {
    #[cfg(all(windows, windows_agent_browser_reviewed))]
    fn preflight_capture(&self) -> Result<(), Value> {
        Ok(())
    }

    fn launch_capture(
        &self,
        accepted: &AcceptedBindFacts,
        launch_attempt_id: &str,
        placement: &CapturePlacement,
    ) -> Result<Box<dyn CaptureBrowser>, CaptureLaunchRefusal> {
        std::fs::write(placement.profile_directory().join(MARKER), b"synthetic").unwrap();
        assert!(!self.panics, "synthetic failure of the capture launch task");
        self.inner
            .launch_capture(accepted, launch_attempt_id, placement)
    }
}

/// The capture that created a profile disposes of it only on proof that no
/// browser it started uses it: a successful close, or no browser started.
/// A failed close or a launch task that failed after it may have started a
/// browser keeps the profile with its contents, whatever the launcher's
/// policy, and the next sign-in is refused without a launch.
#[tokio::test]
async fn a_creating_capture_disposes_only_on_close_or_absence_proof() {
    for case in ["closed", "never_started", "close_failed", "handle_lost"] {
        let tree = Tree::new();
        let fixture = host_fixture(&tree);
        fixture.module.set_launcher(Arc::new(MarkingLauncher {
            inner: Arc::clone(&fixture.launcher),
            panics: case == "handle_lost",
        }));
        {
            let mut script = fixture.launcher.script.lock().unwrap();
            script.close_fails = case == "close_failed";
            if case == "never_started" {
                script.launch_refusal =
                    Some(json!({"outcome": "internal_failure", "stage": "executable"}));
            }
        }
        let (outcome, _) = capture(&fixture, &ollama(), allow()).await;
        match case {
            "closed" => {
                assert_eq!(outcome.reply["outcome"], "captured", "{}", outcome.reply);
                assert_eq!(outcome.journal.deletion_succeeded, Some(true));
                assert_eq!(tree.entries(), Vec::<PathBuf>::new(), "{case}");
            }
            "never_started" => {
                assert_eq!(outcome.reply["outcome"], "capture_launch_failed");
                assert_eq!(outcome.reply["stage"], "executable");
                assert_eq!(outcome.journal.deletion_succeeded, Some(true));
                assert_eq!(tree.entries(), Vec::<PathBuf>::new(), "{case}");
            }
            _ => {
                assert_ne!(outcome.reply["outcome"], "captured", "{}", outcome.reply);
                assert_eq!(
                    outcome.journal.deletion_succeeded,
                    Some(false),
                    "{case}: {}",
                    outcome.reply
                );
                assert_eq!(fixture.vault.calls(), 0, "{case}");
                let entries = tree.entries();
                assert_eq!(entries.len(), 1, "{case}");
                assert!(entries[0].join(MARKER).exists(), "{case}");

                set_use(&fixture, None);
                let launches = fixture.launcher.launches.load(SeqCst);
                let (outcome, _) = capture(&fixture, &ollama(), allow()).await;
                assert_eq!(outcome.reply, residue_reply(&entries[0]), "{case}");
                assert_eq!(fixture.launcher.launches.load(SeqCst), launches, "{case}");
                assert!(entries[0].join(MARKER).exists(), "{case}");
            }
        }
    }
}

/// Poll one capture until a call waits in `gate`, then drop it, as a caller
/// that goes away does.
async fn drop_capture_inside(fixture: &Fixture, gate: &Arc<BlockingGate>) {
    let request = ollama();
    let first = capture(fixture, &request, allow());
    tokio::pin!(first);
    let waiting = Arc::clone(gate);
    let entered = tokio::task::spawn_blocking(move || waiting.wait_entered());
    tokio::select! {
        (outcome, _) = &mut first => {
            panic!("the capture ended before reaching the gate: {}", outcome.reply)
        }
        entered = entered => assert!(entered.unwrap(), "the capture never reached the gate"),
    }
}

/// While the dropped capture's blocking work runs, another capture is
/// refused and starts no cleanup and no browser, and the startup cleanup
/// stays away.
async fn assert_slot_held(fixture: &Fixture, launches: usize) {
    let queries = journal_queries(fixture);
    let (outcome, question) = tokio::time::timeout(
        Duration::from_secs(10),
        capture(fixture, &ollama(), allow()),
    )
    .await
    .expect("a second capture waited on the first one's work");
    assert_eq!(outcome.reply["outcome"], "capture_in_progress");
    assert!(question.is_none());
    fixture.module.sweep_at_startup();
    assert_eq!(journal_queries(fixture), queries);
    assert_eq!(use_reads(fixture), Vec::<PathBuf>::new());
    assert_eq!(fixture.launcher.launches.load(SeqCst), launches);
    assert_eq!(fixture.vault.calls(), 0);
}

/// Open `gate` and wait until the dropped capture's work has released the
/// slot; then captures go on, and the next one removes the profile the
/// dropped one left.
async fn release_and_capture(fixture: &Fixture, gate: &BlockingGate, launches: usize) {
    gate.open();
    tokio::time::timeout(Duration::from_secs(30), fixture.module.slot_released())
        .await
        .expect("the slot was never released");
    assert_eq!(fixture.launcher.launches.load(SeqCst), launches);
    let (outcome, _) = capture(fixture, &ollama(), allow()).await;
    assert_eq!(outcome.reply["outcome"], "captured", "{}", outcome.reply);
    assert_eq!(fixture.launcher.launches.load(SeqCst), launches + 1);
    assert!(
        fixture.fs.contents().is_empty(),
        "{:?}",
        fixture.fs.contents()
    );
}

/// A capture dropped while its browser launch runs keeps the capture slot
/// until that launch has returned.
#[tokio::test]
async fn a_dropped_capture_keeps_the_slot_until_its_launch_ends() {
    let fixture = fixture();
    let gate = Arc::new(BlockingGate::default());
    *fixture.launcher.launch_gate.lock().unwrap() = Some(Arc::clone(&gate));
    drop_capture_inside(&fixture, &gate).await;
    assert_eq!(fixture.fs.contents().len(), 1, "the profile was created");
    assert_slot_held(&fixture, 0).await;
    assert_eq!(fixture.fs.contents().len(), 1);
    *fixture.launcher.launch_gate.lock().unwrap() = None;
    release_and_capture(&fixture, &gate, 1).await;
}

/// A capture dropped while its browser closes keeps the capture slot until
/// that close has returned.
#[tokio::test]
async fn a_dropped_capture_keeps_the_slot_until_its_close_ends() {
    let fixture = fixture();
    let gate = Arc::new(BlockingGate::default());
    *fixture.launcher.close_gate.lock().unwrap() = Some(Arc::clone(&gate));
    drop_capture_inside(&fixture, &gate).await;
    assert_slot_held(&fixture, 1).await;
    assert_eq!(
        fixture.fs.contents().len(),
        1,
        "the profile was removed early"
    );
    *fixture.launcher.close_gate.lock().unwrap() = None;
    release_and_capture(&fixture, &gate, 1).await;
}

/// When browser work unwinds after its caller is gone, the browser is
/// dropped before the capture slot is released: while that drop is still
/// running, another capture is refused and the startup cleanup stays away.
#[tokio::test]
async fn an_unwinding_browser_task_drops_its_browser_before_the_slot() {
    let fixture = fixture();
    let (close, drop_gate) = (
        Arc::new(BlockingGate::default()),
        Arc::new(BlockingGate::default()),
    );
    *fixture.launcher.close_gate.lock().unwrap() = Some(Arc::clone(&close));
    *fixture.launcher.drop_gate.lock().unwrap() = Some(Arc::clone(&drop_gate));
    fixture.launcher.script.lock().unwrap().close_panics = true;
    drop_capture_inside(&fixture, &close).await;

    // The close now panics; the browser's drop then waits in its gate.
    close.open();
    let dropping = Arc::clone(&drop_gate);
    assert!(
        tokio::task::spawn_blocking(move || dropping.wait_entered())
            .await
            .unwrap(),
        "the browser was never dropped"
    );
    assert!(
        fixture.module.try_begin().is_none(),
        "the slot was released before the browser's drop ended"
    );
    assert_slot_held(&fixture, 1).await;

    drop_gate.open();
    tokio::time::timeout(Duration::from_secs(30), fixture.module.slot_released())
        .await
        .expect("the slot was never released");
    assert!(fixture.module.try_begin().is_some());
}
