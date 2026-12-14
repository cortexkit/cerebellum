use super::*;
use cerebellum_computer::platform::linux::input::bracket::LateRestoreStatus;

type WatchKey = ((usize, u32), usize, crate::egress::RequestId, usize);
static WATCHES: Mutex<BTreeMap<WatchKey, Watch>> = Mutex::new(BTreeMap::new());

pub(super) fn stop_matching(namespace: usize, matches: impl Fn(crate::egress::RequestId) -> bool) {
    for (&(_, space, id, _), watch) in WATCHES.lock().unwrap().iter() {
        if space == namespace && matches(id) {
            request_stop(&watch.stop, 1);
        }
    }
}

pub(super) fn stop_for_app(
    domain: usize,
    pid: u32,
    stopped: &mut Vec<WatchDone>,
    expired: &dyn Fn() -> bool,
) {
    let watches = WATCHES.lock().unwrap();
    if expired() {
        return;
    }
    let first = ((domain, 0), 0, (0, 0, 0), 0);
    for (&((space, target), _, _, _), watch) in watches.range(first..) {
        if space != domain {
            break;
        }
        if target == pid || watch.previous == pid {
            request_stop(&watch.stop, 1);
            stopped.push(Arc::clone(&watch.done));
        }
    }
}

#[cfg(test)]
pub(crate) fn x11_watch_stop_for_test(domain: usize) -> Option<Arc<AtomicU8>> {
    WATCHES
        .lock()
        .unwrap()
        .iter()
        .find_map(|(&((space, _), _, _, _), watch)| {
            (space == domain).then(|| Arc::clone(&watch.stop))
        })
}

struct RegisteredWatch {
    key: WatchKey,
    done: WatchDone,
}

impl RegisteredWatch {
    fn new(
        target: (usize, u32),
        previous: u32,
        namespace: usize,
        request: crate::egress::RequestId,
        stop: &Arc<AtomicU8>,
    ) -> Self {
        // The registry holds an Arc until removal, so another live watch
        // cannot reuse the address even when it reuses the request key.
        let key = (target, namespace, request, Arc::as_ptr(stop) as usize);
        let done = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        WATCHES.lock().unwrap().insert(
            key,
            Watch {
                previous,
                request,
                route_namespace: namespace,
                stop: Arc::clone(stop),
                done: Arc::clone(&done),
            },
        );
        Self { key, done }
    }
}

impl Drop for RegisteredWatch {
    fn drop(&mut self) {
        finish_watch(&self.done);
        WATCHES.lock().unwrap().remove(&self.key);
    }
}

pub(super) fn prepare(
    mut host: Box<dyn RestoreHost>,
    lock: Option<FrontingLockGuard>,
    target: (usize, u32),
    previous: u32,
    request: crate::egress::RequestId,
    namespace: usize,
    stop: Arc<AtomicU8>,
) -> impl FnOnce() -> Option<Value> + Send + 'static {
    let registered = RegisteredWatch::new(target, previous, namespace, request, &stop);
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
    fn stopping_a_reused_request_stops_both_live_x11_watches() {
        let key = (usize::MAX, (1, 2, 3));
        let old_stop = Arc::new(AtomicU8::new(0));
        let new_stop = Arc::new(AtomicU8::new(0));
        let old = RegisteredWatch::new((0, 1), 2, key.0, key.1, &old_stop);
        let _new = RegisteredWatch::new((0, 1), 2, key.0, key.1, &new_stop);

        stop_matching(key.0, |request| request == key.1);
        assert_eq!(new_stop.load(Ordering::Acquire), 1);
        assert_eq!(old_stop.load(Ordering::Acquire), 1);

        drop(old);
        old_stop.store(0, Ordering::Release);
        new_stop.store(0, Ordering::Release);
        stop_matching(key.0, |request| request == key.1);
        assert_eq!(new_stop.load(Ordering::Acquire), 1);
        assert_eq!(old_stop.load(Ordering::Acquire), 0);
    }

    #[test]
    fn binding_either_app_stops_live_x11_watches_after_the_pending_cell_is_gone() {
        let domain = usize::MAX - 19;
        for pid in [11, 12] {
            let pending = register_pending(domain, 11, 12, 0, (1, 2, 3));
            let stop = Arc::clone(&pending.stop);
            let watch = RegisteredWatch::new((domain, 11), 12, 0, (1, 2, 3), &stop);
            drop(pending);

            let mut matching = Vec::new();
            stop_for_app(domain + 1, pid, &mut matching, &|| false);
            stop_for_app(domain, 13, &mut matching, &|| false);
            assert!(matching.is_empty());
            assert_eq!(stop.load(Ordering::Acquire), 0);

            stop_for_app(domain, pid, &mut matching, &|| false);
            assert_eq!(stop.load(Ordering::Acquire), 1);
            assert_eq!(matching.len(), 1);
            assert!(!*matching[0].0.lock().unwrap());
            drop(watch);
            assert!(*matching[0].0.lock().unwrap());
        }
    }
}
