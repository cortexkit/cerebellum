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

struct RegisteredWatch {
    key: WatchKey,
    stop: Arc<AtomicU8>,
}

impl RegisteredWatch {
    fn new(key: WatchKey, stop: &Arc<AtomicU8>) -> Self {
        WATCHES.lock().unwrap().insert(key, Arc::clone(stop));
        Self {
            key,
            stop: Arc::clone(stop),
        }
    }
}

impl Drop for RegisteredWatch {
    fn drop(&mut self) {
        let mut watches = WATCHES.lock().unwrap();
        if watches
            .get(&self.key)
            .is_some_and(|stop| Arc::ptr_eq(stop, &self.stop))
        {
            watches.remove(&self.key);
        }
    }
}

pub(super) fn prepare(
    mut host: Box<dyn RestoreHost>,
    lock: Option<FrontingLockGuard>,
    request: crate::egress::RequestId,
    namespace: usize,
    stop: Arc<AtomicU8>,
) -> impl FnOnce() -> Option<Value> + Send + 'static {
    let registered = RegisteredWatch::new((namespace, request), &stop);
    // New requests may supersede this watch while it waits. The X11 host
    // orders its final checks with the restore write at the X server.
    drop(lock);
    move || {
        let result = host.watch_late_x11(
            Duration::from_millis(budgets::LATE_ACTIVATION_WATCH_MS),
            &|| stop.load(Ordering::Acquire) != 0,
        );
        // The recorder can block on persistence. It must not keep the
        // observer connection alive after the watch ends.
        drop(host);
        drop(registered);
        result.map(|result| {
            use LateRestoreStatus::*;
            let status = match result.status {
                Restored => "restored",
                SentWithInputObserved => "sent_with_input_observed",
                Person => "skipped_person",
                Coverage => "skipped_coverage",
                Stale => "skipped_stale",
                WmRefused => "failed",
            };
            json!({"cleanup": "restore", "target_xid": result.target,
                "previous_xid": result.previous, "restore": status,
                "person_input_during_fronting": matches!(result.status, Person | SentWithInputObserved)})
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_x11_watch_does_not_remove_its_replacement() {
        let key = (usize::MAX, (1, 2, 3));
        let old_stop = Arc::new(AtomicU8::new(0));
        let new_stop = Arc::new(AtomicU8::new(0));
        let old = RegisteredWatch::new(key, &old_stop);
        let _new = RegisteredWatch::new(key, &new_stop);

        drop(old);
        stop_matching(key.0, |request| request == key.1);
        assert_eq!(new_stop.load(Ordering::Acquire), 1);
        assert_eq!(old_stop.load(Ordering::Acquire), 0);
    }
}
