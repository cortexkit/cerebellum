use crate::browser_launch_service::AutomaticHooks;
use cerebellum_windows::{FileIdentity, RetainedProcessHandle};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, OnceLock,
    },
    time::{Duration, Instant},
};

pub fn creation_clock(
    at_creation: Arc<AtomicBool>,
    start: Instant,
    cancel_at_gate: bool,
    launch_ms: u64,
) -> AutomaticHooks {
    AutomaticHooks {
        before_creation: Some(Arc::new({
            let at_creation = at_creation.clone();
            move || {
                crate::windows_launch::launch_trace::mark("before creation");
                at_creation.store(true, Ordering::SeqCst);
            }
        })),
        now: Some(Arc::new({
            let at_creation = at_creation.clone();
            move || {
                if !cancel_at_gate && at_creation.load(Ordering::SeqCst) {
                    start + Duration::from_millis(launch_ms)
                } else {
                    start
                }
            }
        })),
        ..AutomaticHooks::default()
    }
}

pub fn discovery_count(reads: Arc<AtomicUsize>) -> AutomaticHooks {
    AutomaticHooks {
        before_discovery: Some(Arc::new({
            let reads = reads.clone();
            move || {
                reads.fetch_add(1, Ordering::SeqCst);
            }
        })),
        ..AutomaticHooks::default()
    }
}

pub fn hold_install_during_launch(
    selected: PathBuf,
    parked: PathBuf,
    replacement: PathBuf,
    original_id: FileIdentity,
    replacement_id: FileIdentity,
    swaps: Arc<AtomicUsize>,
    reads: Arc<AtomicUsize>,
    swap_before_creation: bool,
) -> AutomaticHooks {
    let file_id =
        |path: &Path| cerebellum_windows::file_identity(&fs::File::open(path).unwrap()).unwrap();
    let gate: Arc<dyn Fn() + Send + Sync> = Arc::new({
        let (selected, parked, replacement, swaps) = (
            selected.clone(),
            parked.clone(),
            replacement.clone(),
            swaps.clone(),
        );
        move || {
            if swaps.fetch_add(1, Ordering::SeqCst) == 0 {
                fs::rename(&selected, &parked)
                    .expect_err("the launcher must hold the original image");
                assert_eq!(file_id(&selected), original_id);
                assert_eq!(file_id(&replacement), replacement_id);
            }
        }
    });
    AutomaticHooks {
        before_creation: swap_before_creation.then(|| gate.clone()),
        before_resume: (!swap_before_creation).then_some(gate),
        before_discovery: Some(Arc::new({
            let reads = reads.clone();
            move || {
                reads.fetch_add(1, Ordering::SeqCst);
            }
        })),
        ..AutomaticHooks::default()
    }
}

pub fn mismatch_final_image(
    child: Arc<OnceLock<RetainedProcessHandle>>,
    held_id: FileIdentity,
    different_id: FileIdentity,
) -> AutomaticHooks {
    AutomaticHooks {
        map_final_image_id: Some(Arc::new({
            let child = child.clone();
            move |process, observed| {
                assert_eq!(observed, held_id, "expected a native read of the held file");
                let root = process.retain_job_member(process.pid()).unwrap();
                assert!(!root.exit_signaled().unwrap());
                child.set(root).expect("final image read must occur once");
                crate::windows_launch::launch_trace::mark("final image reading");
                // Change only the observed ID so the real comparison refuses.
                different_id
            }
        })),
        ..AutomaticHooks::default()
    }
}
