use std::{io, sync::Arc};

use tokio::{
    task::spawn_blocking,
    time::{sleep_until, timeout_at, Instant},
};

use super::{
    call_code,
    generation::Generation,
    records::{AppliedSnapshot, InstalledPackage},
    removal::DeferredRemovals,
    Failure, Reconciler, COPY_WORKER_BUSY, COPY_WORKER_BUSY_COUNT, DEADLINE, UNAVAILABLE,
};
use crate::ability_catalog::{
    module_load::read_loadable_package,
    reader::{CatalogReadRoute, CatalogReader, ReadError},
    remaining,
    verify::VerifyError,
};

impl Reconciler {
    pub(in crate::ability_catalog) async fn wait_for_copy_retry(&self) {
        let mut requested = self.copy_retry_at.subscribe();
        loop {
            let at = requested
                .wait_for(Option::is_some)
                .await
                .expect("the reconciler owns the retry sender")
                .expect("waited for a deferred retry");
            // Cancel the wait if another refresh reaches the read first. Neither
            // backoff expiry nor taking the slot consumes the request.
            tokio::select! {
                biased;
                changed = requested.changed() => changed.expect("the reconciler owns the retry sender"),
                () = async {
                    if at > Instant::now() {
                        sleep_until(at).await;
                    }
                    let _permit = self.copy_worker_slot.acquire().await.expect("the copy slot is never closed");
                } => return,
            }
        }
    }

    pub(in crate::ability_catalog) fn back_off_copy_retry(&self, at: Instant) {
        self.copy_retry_at.send_if_modified(|requested| {
            if let Some(requested) = requested {
                *requested = at;
                true
            } else {
                false
            }
        });
    }

    pub(super) async fn verify_target(
        &self,
        route: &mut dyn CatalogReadRoute,
        generation: &Generation,
        revision: u64,
        retained: &DeferredRemovals,
        deadline: Instant,
    ) -> Result<
        (
            AppliedSnapshot,
            Vec<Arc<crate::ability_catalog::copy_store::Hold>>,
        ),
        Failure,
    > {
        let mut packages = retained.clone();
        let mut holds = Vec::new();
        let id = Some(generation.id.as_str());
        let mut reader = CatalogReader::new(route, deadline);
        for (name, entry) in &generation.abilities {
            // Grants are keyed by name, so a deferred removal must keep the old incarnation.
            if packages.contains_key(name) {
                continue;
            }
            let copies = Arc::clone(&self.copies);
            let pin = entry.pin.clone();
            let (package, hold) = match self
                .run_copy_work(id, deadline, move || copies.load_prefetched(&pin))
                .await?
            {
                Some((spec, copy)) => (
                    InstalledPackage::verified(entry.incarnation.clone(), spec, &copy.package),
                    copy.into_hold(),
                ),
                None => {
                    let verified = read_loadable_package(&mut reader, &entry.pin, deadline)
                        .await
                        .map_err(|error| {
                            self.copies.health.record(&entry.pin, &error);
                            Failure::new(id, verify_code(error))
                        })?;
                    let package = InstalledPackage::verified(
                        entry.incarnation.clone(),
                        verified.spec.clone(),
                        &verified.package,
                    );
                    let copies = Arc::clone(&self.copies);
                    let hold = self
                        .run_copy_work(id, deadline, move || {
                            copies.stage(verified).and_then(|copy| copy.publish())
                        })
                        .await?;
                    self.copies
                        .health
                        .clear_staged(std::slice::from_ref(&entry.pin));
                    (package, hold)
                }
            };
            packages.insert(name.clone(), package);
            holds.push(hold);
        }
        Ok((
            AppliedSnapshot {
                revision,
                generation_id: Some(generation.id.clone()),
                packages,
            },
            holds,
        ))
    }

    async fn run_copy_work<T: Send + 'static>(
        &self,
        id: Option<&str>,
        deadline: Instant,
        work: impl FnOnce() -> io::Result<T> + Send + 'static,
    ) -> Result<T, Failure> {
        remaining(deadline).map_err(|error| Failure::new(id, error.code))?;
        let permit = Arc::clone(&self.copy_worker_slot)
            .try_acquire_owned()
            .map_err(|_| {
                self.copy_retry_at.send_if_modified(|requested| {
                    if requested.is_some() {
                        return false;
                    }
                    *requested = Some(Instant::now());
                    true
                });
                COPY_WORKER_BUSY_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Failure::new(id, COPY_WORKER_BUSY)
            })?;
        let worker = spawn_blocking(move || {
            let result = remaining(deadline)
                .map_err(|_| DEADLINE)
                .and_then(|()| work().map_err(|_| UNAVAILABLE));
            // A timed-out caller leaves the permit with the worker. On an abandoned
            // result, drop the copy hold before releasing the slot: cleanup can use the disk.
            (result, permit)
        });
        let (result, _permit) = timeout_at(deadline, worker)
            .await
            .map_err(|_| Failure::new(id, DEADLINE))?
            .map_err(|_| Failure::new(id, UNAVAILABLE))?;
        result.map_err(|code| Failure::new(id, code))
    }
}

fn verify_code(error: VerifyError) -> String {
    match error.refusal() {
        Ok((code, _)) => code.into(),
        Err(ReadError::Call(error)) => call_code(error),
        Err(ReadError::Deadline) => DEADLINE.into(),
        Err(_) => UNAVAILABLE.into(),
    }
}
