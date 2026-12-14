use super::*;
use cerebellum_computer::platform::linux::input::bracket::LateRestoreStatus;

type WatchKey = (usize, crate::egress::RequestId);
static WATCHES: Mutex<BTreeMap<WatchKey, Arc<AtomicU8>>> = Mutex::new(BTreeMap::new());

pub(super) fn stop_matching(namespace: usize, matches: impl Fn(crate::egress::RequestId) -> bool) {
    for (&(space, id), stop) in WATCHES.lock().unwrap().iter() {
        if space == namespace && matches(id) {
            request_stop(stop, 1);
        }
    }
}

struct RegisteredWatch(WatchKey);

impl Drop for RegisteredWatch {
    fn drop(&mut self) {
        WATCHES.lock().unwrap().remove(&self.0);
    }
}

pub(super) fn prepare(
    mut host: Box<dyn RestoreHost>,
    lock: Option<FrontingLockGuard>,
    request: crate::egress::RequestId,
    namespace: usize,
    stop: Arc<AtomicU8>,
    recorder: Option<LateFrontingRecorder>,
) -> impl FnOnce() + Send + 'static {
    let key = (namespace, request);
    WATCHES.lock().unwrap().insert(key, Arc::clone(&stop));
    // New requests may supersede this watch while it waits. The X11 host
    // orders its final checks with the restore write at the X server.
    drop(lock);
    let registered = RegisteredWatch(key);
    move || {
        let result = host.watch_late_x11(
            Duration::from_millis(budgets::LATE_ACTIVATION_WATCH_MS),
            &|| stop.load(Ordering::Acquire) != 0,
        );
        // The recorder can block on persistence. It must not keep the
        // observer connection alive after the watch ends.
        drop(host);
        drop(registered);
        if let (Some(record), Some(result)) = (recorder, result) {
            use LateRestoreStatus::*;
            let status = match result.status {
                Restored => "restored",
                SentWithInputObserved => "sent_with_input_observed",
                Person => "skipped_person",
                Coverage => "skipped_coverage",
                Stale => "skipped_stale",
                WmRefused => "failed",
            };
            record(json!({"cleanup": "restore", "target_xid": result.target,
                "previous_xid": result.previous, "restore": status,
                "person_input_during_fronting": matches!(result.status, Person | SentWithInputObserved)}));
        }
    }
}
