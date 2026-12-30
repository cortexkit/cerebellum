use super::*;

type WatchKey = ((usize, u32), usize, cerebellum_core::call::RequestId, usize);
static WATCHES: Mutex<BTreeMap<WatchKey, Watch>> = Mutex::new(BTreeMap::new());

#[cfg(any(test, desktop_fixtures))]
use cerebellum_computer::platform::linux::input::bracket::LateRestore;
#[cfg(any(test, desktop_fixtures))]
type RestoreReports = tokio::sync::mpsc::UnboundedSender<LateRestore>;
#[cfg(any(test, desktop_fixtures))]
static REPORTS: Mutex<BTreeMap<usize, RestoreReports>> = Mutex::new(BTreeMap::new());

#[cfg(any(test, desktop_fixtures))]
pub struct X11WatchObserver {
    domain: usize,
    reports: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<LateRestore>>,
}

#[cfg(any(test, desktop_fixtures))]
impl X11WatchObserver {
    pub fn new(domain: usize) -> Self {
        let (sender, reports) = tokio::sync::mpsc::unbounded_channel();
        assert!(REPORTS.lock().unwrap().insert(domain, sender).is_none());
        Self {
            domain,
            reports: reports.into(),
        }
    }

    pub async fn next(&self) -> Option<LateRestore> {
        self.reports.lock().await.recv().await
    }
}

#[cfg(any(test, desktop_fixtures))]
impl Drop for X11WatchObserver {
    fn drop(&mut self) {
        REPORTS.lock().unwrap().remove(&self.domain);
    }
}

pub(super) fn stop_matching(
    namespace: usize,
    matches: impl Fn(cerebellum_core::call::RequestId) -> bool,
) {
    for (&(_, space, id, _), watch) in WATCHES.lock().unwrap().iter() {
        if space == namespace && matches(id) {
            request_stop(&watch.stop, 1);
        }
    }
}

pub(super) fn stop_for_app(
    domain: usize,
    pid: u32,
    cutoff: WatchGeneration,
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
        if watch.generation <= cutoff && (target == pid || watch.previous == pid) {
            request_stop(&watch.stop, 1);
            stopped.push(Arc::clone(&watch.done));
        }
    }
}

#[cfg(any(test, desktop_fixtures))]
pub fn x11_watch_stop_for_test(domain: usize) -> Option<Arc<AtomicU8>> {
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
        request: cerebellum_core::call::RequestId,
        pending: &PendingRegistration,
    ) -> Self {
        let stop = &pending.stop;
        // The registry holds an Arc until removal, so another live watch
        // cannot reuse the address even when it reuses the request key.
        let key = (target, namespace, request, Arc::as_ptr(stop) as usize);
        let done = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        WATCHES.lock().unwrap().insert(
            key,
            Watch {
                generation: pending.generation,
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
    request: cerebellum_core::call::RequestId,
    namespace: usize,
    pending: &PendingRegistration,
) -> impl FnOnce() + Send + 'static {
    let registered = RegisteredWatch::new(target, previous, namespace, request, pending);
    let stop = Arc::clone(&pending.stop);
    #[cfg(any(test, desktop_fixtures))]
    let reports = REPORTS.lock().unwrap().get(&target.0).cloned();
    // New requests may supersede this watch while it waits. The X11 host
    // orders its final checks with the restore write at the X server.
    drop(lock);
    move || {
        let _report = host.watch_late_x11(
            Duration::from_millis(budgets::LATE_ACTIVATION_WATCH_MS),
            &|| stop.load(Ordering::Acquire) != 0,
        );
        drop(host);
        drop(registered);
        #[cfg(any(test, desktop_fixtures))]
        if let (Some(reports), Some(report)) = (reports, _report) {
            let _ = reports.send(report);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_x11_bind_stops_only_older_watches() {
        assert_delayed_bind_stops_only_older_watches(
            usize::MAX - 22,
            |pending, pid| {
                RegisteredWatch::new(pending.key, pid, pending.key.0, (0, 0, 1), pending)
            },
            stop_for_app,
        );
    }

    #[test]
    fn stopping_a_reused_request_stops_both_live_x11_watches() {
        let key = (usize::MAX, (1, 2, 3));
        let target = (usize::MAX - 23, 1);
        let old_pending = register_pending(target.0, target.1, 2, key.0, key.1);
        let new_pending = register_pending(target.0, target.1, 2, key.0, key.1);
        let old = RegisteredWatch::new(target, 2, key.0, key.1, &old_pending);
        let _new = RegisteredWatch::new(target, 2, key.0, key.1, &new_pending);
        let old_stop = Arc::clone(&old_pending.stop);
        let new_stop = Arc::clone(&new_pending.stop);
        drop((old_pending, new_pending));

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
            let watch = RegisteredWatch::new((domain, 11), 12, 0, (1, 2, 3), &pending);
            drop(pending);

            let mut matching = Vec::new();
            let cutoff = capture_watch_generation();
            stop_for_app(domain + 1, pid, cutoff, &mut matching, &|| false);
            stop_for_app(domain, 13, cutoff, &mut matching, &|| false);
            assert!(matching.is_empty());
            assert_eq!(stop.load(Ordering::Acquire), 0);

            stop_for_app(domain, pid, cutoff, &mut matching, &|| false);
            assert_eq!(stop.load(Ordering::Acquire), 1);
            assert_eq!(matching.len(), 1);
            assert!(!*matching[0].0.lock().unwrap());
            drop(watch);
            assert!(*matching[0].0.lock().unwrap());
        }
    }
}
